//! Exercise local decoding under backpressure without an audio device or real model.

mod support;

use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, SourcePipeline, SpeechTranscribing, LOCAL_QUEUE_SECONDS,
};
use freely_core::{AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::Duration;
use support::{next, spawn_pipeline};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

struct DelayedPartial {
    entered: Notify,
    release: Mutex<mpsc::Receiver<Result<(), SttError>>>,
    calls: Mutex<Vec<(SpeechDecodeIntent, usize)>>,
    buffers: Mutex<Vec<usize>>,
    cancelled: AtomicBool,
}

impl SpeechTranscribing for DelayedPartial {
    fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        panic!("expected an explicit decode intent")
    }

    fn transcribe_shared_with_intent(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.calls.lock().push((intent, samples.len()));
        self.buffers.lock().push(samples.as_ptr() as usize);
        let text = if intent == SpeechDecodeIntent::Partial {
            self.entered.notify_one();
            let gate = self.release.lock();
            loop {
                if cancel.load(Ordering::Acquire) {
                    self.cancelled.store(true, Ordering::Release);
                    return Err(SttError::Cancelled);
                }
                match gate.recv_timeout(Duration::from_millis(5)) {
                    Ok(outcome) => break outcome?,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(SttError::Cancelled),
                }
            }
            "partial"
        } else {
            "final"
        };
        Ok(SpeechHypothesis {
            text: text.into(),
            confidence: None,
            token_count: 1,
            processing_ms: 0.0,
        })
    }
}

struct Fixture {
    origin: f64,
    pipeline: Arc<SourcePipeline>,
    decoder: Arc<DelayedPartial>,
    release: mpsc::Sender<Result<(), SttError>>,
}

impl Fixture {
    fn new() -> Self {
        let origin = monotonic_uptime_seconds() - 4.0;
        let (release, receive) = mpsc::channel();
        let decoder = Arc::new(DelayedPartial {
            entered: Notify::new(),
            release: Mutex::new(receive),
            calls: Mutex::new(Vec::new()),
            buffers: Mutex::new(Vec::new()),
            cancelled: AtomicBool::new(false),
        });
        let pipeline = Arc::new(SourcePipeline::new(
            AudioSource::LocalUser,
            SourceEpoch::new(1),
            Arc::new(AudioIngress::new(0.5)),
            decoder.clone(),
            origin,
            None,
        ));
        Self {
            origin,
            pipeline,
            decoder,
            release,
        }
    }

    fn offer(&self, frames: std::ops::Range<u32>, value: f32) {
        for index in frames {
            self.pipeline.ingress.offer(
                &[value; 320],
                16_000.0,
                self.origin + f64::from(index) / 50.0,
            );
        }
    }

    async fn start_slow_partial(&self) {
        self.offer(0..20, 0.1);
        timeout(Duration::from_secs(2), self.decoder.entered.notified())
            .await
            .unwrap();
        self.offer(20..40, 0.1);
    }

    async fn wait_for_ingest(&self) -> bool {
        timeout(Duration::from_secs(1), async {
            while self.pipeline.ingress.snapshot().queued_seconds > 0.0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok()
    }
}

#[tokio::test]
async fn consecutive_slow_prefixes_alternate_two_bounded_windows() {
    let fixture = Fixture::new();
    let (task, _events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    for batch in 2..6 {
        assert!(fixture.wait_for_ingest().await);
        fixture.release.send(Ok(())).unwrap();
        timeout(Duration::from_secs(2), fixture.decoder.entered.notified())
            .await
            .unwrap();
        fixture.offer(batch * 20..(batch + 1) * 20, 0.1);
    }
    assert!(fixture.wait_for_ingest().await);
    fixture.pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    let buffers = fixture.decoder.buffers.lock();
    assert_eq!(buffers.len(), 5);
    assert_ne!(buffers[0], buffers[1]);
    assert_eq!(
        buffers.as_slice(),
        [buffers[0], buffers[1], buffers[0], buffers[1], buffers[0]]
    );
    assert_eq!(fixture.pipeline.snapshot().deferred_partials, 5);
}

#[tokio::test]
async fn a_slow_partial_does_not_lose_audio_or_claim_newer_samples() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    let consumed_during_inference = fixture.wait_for_ingest().await;
    // The incoming speech and ending silence together exceed ring capacity.
    fixture.offer(40..63, 0.0);
    let dropped = fixture.pipeline.ingress.snapshot().dropped_seconds;
    fixture.release.send(Ok(())).unwrap();
    assert_eq!(
        dropped, 0.0,
        "a partial blocked capture until the ring overflowed"
    );
    assert!(consumed_during_inference);

    let TranscriptEvent::Upsert(partial) = next(&mut events).await else {
        panic!("expected the original partial")
    };
    let TranscriptEvent::Finalize(finalized) = next(&mut events).await else {
        panic!("expected the full utterance")
    };
    assert_eq!(partial.id, finalized.id);
    assert_eq!(partial.revision + 1, finalized.revision);
    assert!((partial.end_time - 0.4).abs() < 1e-6);
    assert!((finalized.end_time - 0.8).abs() < 1e-6);
    assert_eq!(
        *fixture.decoder.calls.lock(),
        [
            (SpeechDecodeIntent::Partial, 20 * 320),
            (SpeechDecodeIntent::Final, 63 * 320),
        ]
    );
    fixture.pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(events.try_recv().is_err());
    let metrics = fixture.pipeline.snapshot();
    assert_eq!(metrics.received_frames, 63);
    assert_eq!(metrics.deferred_partials, 1);
    assert!(metrics.max_inference_seconds >= 0.3);
    assert!((metrics.analysis_seconds - 1.26).abs() < 1e-6);
}

#[tokio::test]
async fn a_gap_retracts_the_delayed_prefix_before_the_next_utterance() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    assert!(fixture.wait_for_ingest().await);
    fixture.offer(50..53, 0.1);
    assert!(fixture.wait_for_ingest().await);
    fixture.release.send(Ok(())).unwrap();
    let TranscriptEvent::Upsert(partial) = next(&mut events).await else {
        panic!("expected the original prefix")
    };
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Retract { id, .. } if id == partial.id)
    );
    let TranscriptEvent::Gap(gap) = next(&mut events).await else {
        panic!("expected the discontinuity after the retraction")
    };
    assert_eq!(gap.cause, DiscontinuityCause::DeviceChanged);
    assert!((gap.start_time - 0.8).abs() < 1e-6 && (gap.end_time - 1.0).abs() < 1e-6);
    fixture.pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn source_failure_retires_the_delayed_prefix_without_publishing_it() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    assert!(fixture.wait_for_ingest().await);
    fixture.pipeline.ingress.fail("fixture device disappeared");
    let TranscriptEvent::Gap(gap) = next(&mut events).await else {
        panic!("expected a source failure")
    };
    assert_eq!(gap.cause, DiscontinuityCause::SourceUnavailable);
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.decoder.cancelled.load(Ordering::Acquire));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn closing_ingress_during_an_endpoint_retires_the_delayed_prefix() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    assert!(fixture.wait_for_ingest().await);
    fixture.offer(40..63, 0.0);
    assert!(fixture.wait_for_ingest().await);
    fixture.pipeline.ingress.close();
    timeout(Duration::from_secs(2), task)
        .await
        .expect("closed ingress left a decoder running")
        .unwrap();
    assert!(fixture.decoder.cancelled.load(Ordering::Acquire));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn a_worker_timeout_discards_only_the_pcm_in_that_request() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    assert!(fixture.wait_for_ingest().await);
    fixture.offer(40..63, 0.0);
    assert!(fixture.wait_for_ingest().await);
    fixture.release.send(Err(SttError::WorkerTimedOut)).unwrap();
    let TranscriptEvent::Gap(gap) = next(&mut events).await else {
        panic!("expected an explicit gap for the failed request")
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert!((gap.end_time - 0.4).abs() < 1e-6, "{gap:?}");
    let TranscriptEvent::Finalize(finalized) = next(&mut events).await else {
        panic!("the audio captured after submission was not recovered")
    };
    assert!((finalized.start_time - 0.4).abs() < 1e-6);
    assert!((finalized.end_time - 0.8).abs() < 1e-6);
    assert_eq!(
        *fixture.decoder.calls.lock(),
        [
            (SpeechDecodeIntent::Partial, 20 * 320),
            (SpeechDecodeIntent::Final, 43 * 320),
        ]
    );
    fixture.pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn stop_joins_the_slow_partial_without_publishing_it() {
    let fixture = Fixture::new();
    let (task, mut events) = spawn_pipeline(&fixture.pipeline);
    fixture.start_slow_partial().await;
    assert!(fixture.wait_for_ingest().await);
    fixture.pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.decoder.cancelled.load(Ordering::Acquire));
    assert!(events.try_recv().is_err());
}

struct SlowFinal {
    entered: Notify,
    release: Mutex<mpsc::Receiver<()>>,
    finals: Mutex<Vec<Arc<Vec<f32>>>>,
}

impl SpeechTranscribing for SlowFinal {
    fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        panic!("expected an explicit decode intent")
    }

    fn transcribe_shared_with_intent(
        &self,
        samples: Arc<Vec<f32>>,
        _: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        assert_eq!(intent, SpeechDecodeIntent::Final);
        self.entered.notify_one();
        self.release
            .lock()
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| SttError::Cancelled)?;
        let mut finals = self.finals.lock();
        finals.push(samples);
        Ok(SpeechHypothesis {
            text: format!("utterance {}", finals.len()),
            confidence: None,
            token_count: 1,
            processing_ms: 0.0,
        })
    }
}

#[tokio::test]
async fn utterances_captured_during_a_slow_final_wait_without_a_gap() {
    const UTTERANCE: u32 = 43; // 0.4 s of speech and the silence that ends it.
    let origin = monotonic_uptime_seconds() - 10.0;
    let (release, receive) = mpsc::channel();
    let decoder = Arc::new(SlowFinal {
        entered: Notify::new(),
        release: Mutex::new(receive),
        finals: Mutex::new(Vec::new()),
    });
    let ingress = Arc::new(AudioIngress::new(LOCAL_QUEUE_SECONDS));
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(1),
        Arc::clone(&ingress),
        decoder.clone(),
        origin,
        None,
    ));
    let speech = |utterance: u32| 0.1 + utterance as f32 / 100.0;
    let offer = |utterance: u32| {
        for frame in 0..UTTERANCE {
            let sample = if frame < 20 { speech(utterance) } else { 0.0 };
            let index = utterance * UTTERANCE + frame;
            ingress.offer(&[sample; 320], 16_000.0, origin + f64::from(index) / 50.0);
        }
    };
    offer(0);
    let (task, mut events) = spawn_pipeline(&pipeline);
    timeout(Duration::from_secs(2), decoder.entered.notified())
        .await
        .unwrap();
    // 4.3 s of further speech outlasts the two seconds a cloud source may hold.
    for utterance in 1..6 {
        offer(utterance);
    }
    assert_eq!(ingress.snapshot().dropped_seconds, 0.0);
    for utterance in 0..6 {
        release.send(()).unwrap();
        let TranscriptEvent::Finalize(segment) = next(&mut events).await else {
            panic!("expected only finals")
        };
        assert_eq!(segment.text, format!("utterance {}", utterance + 1));
        let start = f64::from(utterance * UTTERANCE) / 50.0;
        assert!((segment.start_time - start).abs() < 1e-6);
        assert!((segment.end_time - start - 0.4).abs() < 1e-6);
    }
    pipeline.stop();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(events.try_recv().is_err());
    for (utterance, samples) in (0..).zip(decoder.finals.lock().iter()) {
        let mut expected = vec![speech(utterance); 20 * 320];
        expected.resize(UTTERANCE as usize * 320, 0.0);
        assert_eq!(**samples, expected);
    }
}
