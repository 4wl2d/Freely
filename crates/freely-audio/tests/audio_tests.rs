use freely_audio::*;
use freely_core::{
    AudioDiscontinuity, AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment,
};
use freely_diag::{DiagnosticName, FREELY_LOG};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

// =========================================================================
// AudioAdapterTests
// =========================================================================

#[test]
fn ingress_bounds_and_measures_every_dropped_newest_frame() {
    let ingress = AudioIngress::new(2.0);
    for index in 0..50 {
        ingress.offer(&vec![0.25f32; 1_600], 16_000.0, (index as f64) / 10.0);
    }
    let snapshot = ingress.snapshot();
    assert!(snapshot.queued_seconds <= 2.00001);
    assert!((snapshot.queued_seconds + snapshot.dropped_seconds - 5.0).abs() < 0.00001);
    let frames = ingress.drain();
    assert_eq!(frames.first().unwrap().timestamp, 0.0);
    assert!(frames.last().unwrap().timestamp < 2.0);
    assert_eq!(ingress.snapshot().queued_seconds, 0.0);
}

#[test]
fn no_audio_accepted_after_close() {
    let ingress = AudioIngress::default();
    ingress.offer(&[0.0, 1.0], 16_000.0, 0.0);
    ingress.close();
    ingress.offer(&[0.0, 1.0], 16_000.0, 1.0);
    assert!(ingress.drain().is_empty());
}

#[test]
fn sources_have_independent_bounded_state() {
    let local = AudioIngress::default();
    let remote = AudioIngress::default();
    local.offer(&vec![0.1f32; 16_000], 16_000.0, 1.0);
    remote.offer(&vec![0.9f32; 16_000], 16_000.0, 1.0);
    assert_eq!(local.drain()[0].samples[0], 0.1);
    assert_eq!(remote.drain()[0].samples[0], 0.9);
}

#[test]
fn resampler_downsamples_48khz_and_preserves_sine() {
    let source: Vec<f32> = (0..4_800)
        .map(|i| ((i as f64) * 2.0 * std::f64::consts::PI * 440.0 / 48_000.0).sin() as f32)
        .collect();
    let frame = CapturedAudio {
        samples: source,
        sample_rate: 48_000.0,
        timestamp: 12.0,
        sequence: 1,
    };
    let mut norm = AudioNormalizer::new();
    let normalized = norm.convert(&frame).unwrap();
    assert!((normalized.len() as isize - 1_600).abs() <= 16);
    assert!(normalized.iter().all(|s| s.is_finite()));
    let peak = normalized.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
    assert!(peak > 0.9, "expected sine peak > 0.9, got {peak}");
    assert_eq!(frame.timestamp, 12.0);
}

#[test]
fn downsampling_rejects_out_of_band_audio_before_it_aliases_into_speech() {
    for sample_rate in [44_100.0, 48_000.0] {
        let mut normalizer = AudioNormalizer::new();
        let mut output = Vec::new();
        for index in 0..10 {
            let samples = (0..480)
                .map(|offset| {
                    let time = (index * 480 + offset) as f64 / sample_rate;
                    (time * std::f64::consts::TAU * 12_000.0).sin() as f32
                })
                .collect();
            let frame = CapturedAudio {
                samples,
                sample_rate,
                timestamp: index as f64 * 480.0 / sample_rate,
                sequence: index as u64,
            };
            output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
        }
        let steady_state = &output[320..];
        let rms = (steady_state
            .iter()
            .map(|sample| sample * sample)
            .sum::<f32>()
            / steady_state.len() as f32)
            .sqrt();
        assert!(
            rms < 0.05,
            "{sample_rate} Hz input produced alias RMS {rms}"
        );
    }
}

#[test]
fn converter_handles_sequential_blocks_and_rate_changes_without_stale_audio() {
    let mut normalizer = AudioNormalizer::new();
    let mut count = 0usize;
    for index in 0..100 {
        let input = CapturedAudio {
            samples: vec![0.25f32; 1_024],
            sample_rate: 48_000.0,
            timestamp: ((index * 1_024) as f64) / 48_000.0,
            sequence: index as u64,
        };
        count += normalizer.convert(&input).unwrap().len();
    }
    assert!(
        (count as f64 - 102_400.0 / 3.0).abs() < 2.0,
        "got count={count}"
    );

    let direct = CapturedAudio {
        samples: vec![0.9f32; 1_600],
        sample_rate: 16_000.0,
        timestamp: 3.0,
        sequence: 100,
    };
    assert_eq!(normalizer.convert(&direct).unwrap(), direct.samples);

    let restarted = CapturedAudio {
        samples: vec![0.0f32; 4_800],
        sample_rate: 48_000.0,
        timestamp: 4.0,
        sequence: 101,
    };
    assert!(normalizer
        .convert(&restarted)
        .unwrap()
        .iter()
        .all(|&s| s == 0.0));
}

#[test]
fn normalizer_24khz_keeps_the_wider_band_and_rejects_aliasing() {
    let rms_after_downsampling = |frequency: f64| {
        let mut normalizer = AudioNormalizer::for_24khz();
        let mut output = Vec::new();
        let sample_rate = 48_000.0;
        let block = 479;
        for index in 0..12 {
            let samples = (index * block..(index + 1) * block)
                .map(|position| {
                    (position as f64 * std::f64::consts::TAU * frequency / sample_rate).sin() as f32
                })
                .collect();
            let frame = CapturedAudio {
                samples,
                sample_rate,
                timestamp: (index * block) as f64 / sample_rate,
                sequence: index as u64,
            };
            output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
        }
        assert_eq!(output.len(), 12 * block / 2);
        let steady = &output[480..];
        (steady.iter().map(|sample| sample * sample).sum::<f32>() / steady.len() as f32).sqrt()
    };

    assert!(rms_after_downsampling(8_000.0) > 0.6);
    assert!(rms_after_downsampling(18_000.0) < 0.02);
}

#[test]
fn normalizer_24khz_carries_upsample_phase_and_passes_through_native_pcm() {
    let mut normalizer = AudioNormalizer::for_24khz();
    let mut output = Vec::new();
    let frequency = 110.0;
    let sample_rate = 16_000.0;
    let block = 127;
    for index in 0..10 {
        let samples = (index * block..(index + 1) * block)
            .map(|position| {
                (position as f64 * std::f64::consts::TAU * frequency / sample_rate).sin() as f32
            })
            .collect();
        let frame = CapturedAudio {
            samples,
            sample_rate,
            timestamp: (index * block) as f64 / sample_rate,
            sequence: index as u64,
        };
        output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
    }
    assert!(output.len().abs_diff(10 * block * 3 / 2) <= 1);
    for (position, sample) in output.into_iter().enumerate() {
        let expected =
            (position as f64 * std::f64::consts::TAU * frequency / 24_000.0).sin() as f32;
        assert!((sample - expected).abs() < 0.055);
    }

    let native = CapturedAudio {
        samples: vec![-0.5, 0.25, 0.9],
        sample_rate: 24_000.0,
        timestamp: 1.0,
        sequence: 10,
    };
    let normalized = normalizer.convert_into_scratch(&native).unwrap();
    assert_eq!(normalized.as_ptr(), native.samples.as_ptr());
    assert_eq!(normalized, native.samples.as_slice());
}

// =========================================================================
// NativePCMTests
// =========================================================================

#[test]
fn copies_float_stereo_planar_before_native_buffer_is_released() {
    let mut ch0 = vec![0.2f32; 1_024];
    let mut ch1 = vec![0.6f32; 1_024];
    let mut mono = vec![0.0f32; 1_024];
    mixdown_f32_planar(&[&ch0, &ch1], &mut mono);
    let ingress = AudioIngress::default();
    ingress.offer(&mono, 48_000.0, 40.0);
    ch0.fill(0.0);
    ch1.fill(0.0);
    mono.fill(0.0);
    assert!(ingress.snapshot().failure.is_none());
    let frame = ingress.drain().remove(0);
    assert_eq!(frame.samples.len(), 1_024);
    assert!((frame.samples[0] - 0.4).abs() < 0.0001);
    assert_eq!(frame.timestamp, 40.0);
    assert_eq!(frame.sample_rate, 48_000.0);
}

// =========================================================================
// AudioIngressConcurrencyTests
// =========================================================================

#[test]
fn low_backlog_producer_has_zero_loss_while_consumer_and_diagnostics_run_concurrently() {
    let ingress = Arc::new(AudioIngress::new(2.0));
    let complete = Arc::new(AtomicBool::new(false));
    let count = 20_000usize;

    let ing_p = Arc::clone(&ingress);
    let comp_p = Arc::clone(&complete);
    let producer = std::thread::spawn(move || {
        for index in 0..count {
            while ing_p.snapshot().queued_seconds >= 0.05 {
                std::thread::yield_now();
            }
            let samples = [index as f32 / count as f32; 160];
            ing_p.offer(&samples, 16_000.0, (index as f64) / 100.0);
        }
        comp_p.store(true, Ordering::Release);
    });

    let ing_d = Arc::clone(&ingress);
    let comp_d = Arc::clone(&complete);
    let diagnostics = std::thread::spawn(move || {
        let mut samples = 0usize;
        while !comp_d.load(Ordering::Acquire) {
            let _ = ing_d.snapshot();
            samples += 1;
            if samples % 64 == 0 {
                std::thread::yield_now();
            }
        }
        samples
    });

    let mut delivered_samples = 0usize;
    let mut previous_sequence = 0u64;
    let mut ordered = true;
    let mut measured_loss = 0.0f64;

    while !complete.load(Ordering::Acquire) {
        let batch = ingress.drain_batch();
        for frame in batch.frames {
            ordered = ordered && frame.sequence == previous_sequence + 1;
            previous_sequence = frame.sequence;
            let expected = (frame.sequence - 1) as f32 / count as f32;
            assert!(frame.samples.iter().all(|sample| *sample == expected));
            delivered_samples += frame.samples.len();
        }
        measured_loss += batch.losses.iter().map(|l| l.duration).sum::<f64>();
        std::thread::yield_now();
    }
    producer.join().unwrap();
    let final_batch = ingress.drain_batch();
    for frame in final_batch.frames {
        ordered = ordered && frame.sequence == previous_sequence + 1;
        previous_sequence = frame.sequence;
        let expected = (frame.sequence - 1) as f32 / count as f32;
        assert!(frame.samples.iter().all(|sample| *sample == expected));
        delivered_samples += frame.samples.len();
    }
    measured_loss += final_batch.losses.iter().map(|l| l.duration).sum::<f64>();
    assert!(diagnostics.join().unwrap() > 0);
    assert_eq!(delivered_samples, count * 160);
    assert!(ordered);
    assert_eq!(measured_loss, 0.0);
    assert_eq!(ingress.snapshot().dropped_seconds, 0.0);
    assert_eq!(ingress.snapshot().received_frames, count as u64);
    assert_eq!(ingress.snapshot().queued_seconds, 0.0);
    assert!(ingress.snapshot().failure.is_none());
    ingress.close();
}

#[test]
fn close_and_drain_can_race_publication_without_leaving_frames() {
    for _ in 0..100 {
        let ingress = Arc::new(AudioIngress::new(0.2));
        let started = Arc::new(AtomicBool::new(false));
        let ing_p = Arc::clone(&ingress);
        let st_p = Arc::clone(&started);
        let producer = std::thread::spawn(move || {
            let samples = vec![0.3f32; 320];
            for index in 0..300 {
                ing_p.offer(&samples, 16_000.0, (index as f64) / 50.0);
                if index == 0 {
                    st_p.store(true, Ordering::Release);
                }
            }
        });
        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let _ = ingress.drain_batch();
        ingress.close();
        ingress.close();
        producer.join().unwrap();
        assert!(ingress.drain_batch().frames.is_empty());
        assert_eq!(ingress.snapshot().queued_seconds, 0.0);
        let received = ingress.snapshot().received_frames;
        ingress.offer(&[0.3], 16_000.0, 100.0);
        assert_eq!(ingress.snapshot().received_frames, received);
    }
}

// =========================================================================
// SourcePipelineTests
// =========================================================================

struct FixtureTranscriber {
    calls: AtomicUsize,
}

impl SpeechTranscribing for FixtureTranscriber {
    fn transcribe(
        &self,
        _samples: &[f32],
        _cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(SpeechHypothesis {
            text: "What is the current source question".to_string(),
            confidence: None,
            token_count: 6,
            processing_ms: 0.5,
        })
    }
}

struct ScriptedTranscriber(Mutex<VecDeque<Result<&'static str, SttError>>>);

impl SpeechTranscribing for ScriptedTranscriber {
    fn transcribe(
        &self,
        _samples: &[f32],
        _cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        let text = self.0.lock().pop_front().expect("unexpected decode")?;
        Ok(SpeechHypothesis {
            text: text.into(),
            confidence: None,
            token_count: 1,
            processing_ms: 0.0,
        })
    }
}

#[tokio::test]
async fn short_utterance_keeps_partial_and_final_decode_intent_distinct() {
    struct RecordingTranscriber {
        decoder: ScriptedTranscriber,
        calls: Mutex<Vec<(SpeechDecodeIntent, usize)>>,
    }

    impl SpeechTranscribing for RecordingTranscriber {
        fn transcribe(
            &self,
            samples: &[f32],
            cancel: &AtomicBool,
        ) -> Result<SpeechHypothesis, SttError> {
            self.decoder.transcribe(samples, cancel)
        }

        fn transcribe_shared_with_intent(
            &self,
            samples: Arc<Vec<f32>>,
            cancel: &AtomicBool,
            intent: SpeechDecodeIntent,
        ) -> Result<SpeechHypothesis, SttError> {
            self.calls.lock().push((intent, samples.len()));
            self.decoder.transcribe(&samples, cancel)
        }
    }

    let decoder = Arc::new(RecordingTranscriber {
        decoder: ScriptedTranscriber(Mutex::new(VecDeque::from([Ok("question"), Ok("question")]))),
        calls: Mutex::new(Vec::new()),
    });
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(2),
        Arc::clone(&ingress),
        decoder.clone(),
        origin,
        None,
    ));
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let running = Arc::clone(&pipeline);
    let task = tokio::spawn(async move {
        running.run(|event| events.send(event).unwrap()).await;
    });

    const FRAME_SAMPLES: usize = 320;
    let speech_frames = 20;
    let silence_frames = SpeechWindow::ENDING_SILENCE_SAMPLES.div_ceil(FRAME_SAMPLES);
    for frame in 0..speech_frames {
        ingress.offer(
            &[0.1; FRAME_SAMPLES],
            16_000.0,
            origin + frame as f64 / 50.0,
        );
    }
    let TranscriptEvent::Upsert(partial) = next_decode_event(&mut received).await else {
        panic!("expected a partial during speech");
    };
    for frame in speech_frames..speech_frames + silence_frames {
        ingress.offer(
            &[0.0; FRAME_SAMPLES],
            16_000.0,
            origin + frame as f64 / 50.0,
        );
    }
    let TranscriptEvent::Finalize(finalized) = next_decode_event(&mut received).await else {
        panic!("expected a final at the end of the short utterance");
    };
    assert_eq!(finalized.id, partial.id);
    assert_eq!(finalized.revision, partial.revision + 1);
    assert_eq!(finalized.text, partial.text);
    assert_eq!(
        *decoder.calls.lock(),
        [
            (SpeechDecodeIntent::Partial, speech_frames * FRAME_SAMPLES),
            (
                SpeechDecodeIntent::Final,
                (speech_frames + silence_frames) * FRAME_SAMPLES
            ),
        ]
    );

    pipeline.stop();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[cfg(feature = "speech-benchmark")]
#[tokio::test]
async fn benchmark_decode_observes_suppressed_windows_and_emitted_revisions() {
    struct ObservedTranscriber {
        decoder: ScriptedTranscriber,
        timings: tokio::sync::mpsc::UnboundedSender<(BenchmarkDecodeTiming, String)>,
    }

    impl SpeechTranscribing for ObservedTranscriber {
        fn transcribe(
            &self,
            samples: &[f32],
            cancel: &AtomicBool,
        ) -> Result<SpeechHypothesis, SttError> {
            self.decoder.transcribe(samples, cancel)
        }

        fn observe_benchmark_decode(&self, timing: BenchmarkDecodeTiming, hypothesis: &str) {
            self.timings.send((timing, hypothesis.to_owned())).unwrap();
        }
    }

    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::default());
    let (timings, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(2),
        Arc::clone(&ingress),
        Arc::new(ObservedTranscriber {
            decoder: ScriptedTranscriber(Mutex::new(VecDeque::from([
                Ok("first"),
                Ok("first"),
                Ok(""),
                Ok("final"),
            ]))),
            timings,
        }),
        origin,
        None,
    ));
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let running = Arc::clone(&pipeline);
    let task = tokio::spawn(async move {
        running.run(|event| events.send(event).unwrap()).await;
    });

    let mut previous_end = origin;
    for (batch, (revision, expected_hypothesis)) in [
        (Some(1), "first"),
        (None, "first"),
        (None, ""),
        (Some(2), "final"),
    ]
    .into_iter()
    .enumerate()
    {
        let is_final = batch == 3;
        let amplitude = if is_final { 0.0 } else { 0.1 };
        for frame in batch * 25..(batch + 1) * 25 {
            ingress.offer(&[amplitude; 320], 16_000.0, origin + frame as f64 / 50.0);
        }
        let (timing, hypothesis) = tokio::time::timeout(Duration::from_secs(2), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(timing.source, AudioSource::SystemAudio);
        assert_eq!(timing.stream_epoch, SourceEpoch::new(2));
        assert_eq!(timing.is_final, is_final);
        assert_eq!(timing.emitted_revision, revision);
        assert_eq!(hypothesis, expected_hypothesis);
        assert!((timing.represented_start_uptime_seconds - origin).abs() < 1e-8);
        assert!(timing.submitted_uptime_seconds <= timing.returned_uptime_seconds);
        assert!(timing.represented_end_uptime_seconds > previous_end);
        previous_end = timing.represented_end_uptime_seconds;
        if let Some(revision) = revision {
            let segment = match next_decode_event(&mut received).await {
                TranscriptEvent::Upsert(segment) if !is_final => segment,
                TranscriptEvent::Finalize(segment) if is_final => segment,
                event => panic!("unexpected event {event:?}"),
            };
            assert_eq!(segment.id, timing.segment_id);
            assert_eq!(segment.revision, revision);
            if is_final {
                assert!(timing.represented_end_uptime_seconds > origin + segment.end_time);
            }
        }
    }

    pipeline.stop();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn queued_endpoint_overtakes_stale_partial_after_busy_decoder() {
    let origin = monotonic_uptime_seconds() - 10.0;
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(1),
        ingress.clone(),
        Arc::new(ScriptedTranscriber(Mutex::new(VecDeque::from([
            Ok("first"),
            Ok("second"),
            Ok("unnecessary decode"),
        ])))),
        origin,
        None,
    ));
    // While the first final is being processed, the end of the second
    // utterance arrives. Both utterances must retain their full boundaries.
    for frame in 0..63 {
        let sample = if (20..43).contains(&frame) { 0.0 } else { 0.1 };
        ingress.offer(&[sample; 320], 16_000.0, origin + frame as f64 / 50.0);
    }
    let mut events = Vec::new();
    let run = pipeline.run(|event| {
        if events.is_empty() {
            for frame in 63..86 {
                ingress.offer(&[0.0; 320], 16_000.0, origin + frame as f64 / 50.0);
            }
        } else if matches!(event, TranscriptEvent::Finalize(_)) {
            pipeline.stop();
        }
        events.push(event);
    });
    tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap();
    assert!(matches!(
        events.as_slice(),
        [TranscriptEvent::Finalize(first), TranscriptEvent::Finalize(second)]
            if first.text == "first" && second.text == "second"
                && first.end_time < second.start_time && second.end_time > 1.25
    ));
    assert_eq!(pipeline.snapshot().received_frames, 86);
    assert_eq!(pipeline.snapshot().dropped_seconds, 0.0);
}

#[tokio::test]
async fn terminal_source_failure_retracts_only_the_unfinished_window() {
    for device_lost in [true, false] {
        let origin = monotonic_uptime_seconds() - 1.0;
        let ingress = Arc::new(AudioIngress::default());
        let pipeline = Arc::new(SourcePipeline::new(
            AudioSource::SystemAudio,
            SourceEpoch::new(7),
            ingress.clone(),
            Arc::new(ScriptedTranscriber(Mutex::new(VecDeque::from([
                Ok("unfinished"),
                Err(SttError::InferenceFailed("fixture error".into())),
            ])))),
            origin,
            None,
        ));
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let running = pipeline.clone();
        let task = tokio::spawn(async move {
            running.run(|event| events.send(event).unwrap()).await;
        });
        ingress.offer(&[0.1; 8_000], 16_000.0, origin);
        let TranscriptEvent::Upsert(partial) = next_decode_event(&mut received).await else {
            panic!("expected partial before failure");
        };
        let expected = if device_lost {
            ingress.fail("disconnected");
            DiscontinuityCause::SourceUnavailable
        } else {
            ingress.offer(&[0.1; 8_000], 16_000.0, origin + 0.5);
            DiscontinuityCause::DecodingFailure
        };
        assert!(matches!(
            next_decode_event(&mut received).await,
            TranscriptEvent::Retract { id, source, stream_epoch, revision, sequence }
                if id == partial.id && source == partial.source && stream_epoch == partial.stream_epoch
                    && revision == partial.revision + 1 && sequence == Some(partial.sequence)
        ));
        let TranscriptEvent::Gap(gap) = next_decode_event(&mut received).await else {
            panic!("expected one terminal gap");
        };
        assert_eq!(gap.cause, expected);
        assert_eq!(gap.start_time, partial.start_time);
        assert!(gap.end_time >= partial.end_time);
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(received.try_recv().is_err());
        assert!(pipeline.snapshot().failure.is_some());
        assert!(!ingress.is_accepting());
    }
}

#[tokio::test]
async fn disconnected_worker_retracts_its_partial_and_keeps_receiving_new_audio() {
    assert_recovery_then_terminal_loss(
        SttError::WorkerDisconnected,
        SttError::WorkerDisconnected,
        SttError::WorkerDisconnected,
    )
    .await;
}

#[tokio::test]
async fn worker_deadline_discards_the_window_and_shares_the_recovery_limit() {
    assert_recovery_then_terminal_loss(
        SttError::WorkerTimedOut,
        SttError::WorkerDisconnected,
        SttError::WorkerTimedOut,
    )
    .await;
}

async fn assert_recovery_then_terminal_loss(
    first_loss: SttError,
    second_loss: SttError,
    terminal_loss: SttError,
) {
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(2),
        Arc::clone(&ingress),
        Arc::new(ScriptedTranscriber(Mutex::new(VecDeque::from([
            Ok("before"),
            Err(first_loss),
            Ok("after"),
            Err(second_loss),
            Err(terminal_loss),
        ])))),
        origin,
        None,
    ));
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let running = Arc::clone(&pipeline);
    let task = tokio::spawn(async move {
        running
            .run(|event| {
                let _ = events.send(event);
            })
            .await;
    });
    let offer = |batch: usize| {
        for frame in batch * 25..(batch + 1) * 25 {
            ingress.offer(&[0.1; 320], 16_000.0, origin + frame as f64 / 50.0);
        }
    };

    offer(0);
    let TranscriptEvent::Upsert(partial) = next_decode_event(&mut received).await else {
        panic!("expected partial before worker loss");
    };
    offer(1);
    assert!(matches!(
        next_decode_event(&mut received).await,
        TranscriptEvent::Retract { id, revision, .. }
            if id == partial.id && revision == partial.revision + 1
    ));
    let TranscriptEvent::Gap(gap) = next_decode_event(&mut received).await else {
        panic!("expected a gap for the discarded window");
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert!((gap.start_time - 0.0).abs() < 0.00001);
    assert!((gap.end_time - 1.0).abs() < 0.00001);
    assert!(pipeline.snapshot().failure.is_none());

    offer(2);
    let TranscriptEvent::Upsert(resumed) = next_decode_event(&mut received).await else {
        panic!("expected transcription from new audio");
    };
    assert_eq!(resumed.text, "after");
    assert_ne!(resumed.id, partial.id);
    assert_eq!(resumed.sequence, partial.sequence + 1);
    assert!((resumed.start_time - 1.0).abs() < 0.00001);
    assert_eq!(pipeline.snapshot().received_frames, 75);

    // A successful decode permits another recovery. A failure on its next
    // decode, with no intervening result, stops the source via the usual path.
    offer(3);
    assert!(matches!(
        next_decode_event(&mut received).await,
        TranscriptEvent::Retract { id, .. } if id == resumed.id
    ));
    assert!(matches!(
        next_decode_event(&mut received).await,
        TranscriptEvent::Gap(gap) if gap.cause == DiscontinuityCause::DecodingFailure
    ));
    assert!(pipeline.snapshot().failure.is_none());

    offer(4);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("a consecutive disconnect must stop the source")
        .unwrap();
    assert!(pipeline.snapshot().failure.is_some());
    assert_eq!(pipeline.snapshot().received_frames, 125);
}

async fn next_decode_event(
    received: &mut tokio::sync::mpsc::UnboundedReceiver<TranscriptEvent>,
) -> TranscriptEvent {
    tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .expect("expected a decode event")
        .expect("source stopped before the expected decode event")
}

#[test]
fn frozen_source_specific_vad_admits_quiet_remote_speech_without_lowering_local_floor() {
    let mut remote = SpeechWindow::system_default();
    let mut local = SpeechWindow::local_default();
    for index in 0..100 {
        let silence = vec![0.00005f32; 320];
        remote.append(&silence, (index as f64) / 50.0);
        local.append(&silence, (index as f64) / 50.0);
    }
    for index in 100..125 {
        let quiet_speech = vec![0.0015f32; 320];
        remote.append(&quiet_speech, (index as f64) / 50.0);
        local.append(&quiet_speech, (index as f64) / 50.0);
    }
    assert!(remote.can_decode());
    assert!(!local.can_decode());
    assert_eq!(local.rms_floor, 0.004);
    assert_eq!(remote.rms_floor, 0.001);
}

#[test]
fn ingress_loss_intervals_carry_exact_duration_and_are_consumed_once() {
    let ingress = AudioIngress::new(0.2);
    for index in 0..5 {
        ingress.offer(&vec![0.1f32; 1_600], 16_000.0, 40.0 + (index as f64) / 10.0);
    }
    let mut batch = AudioIngressBatch::default();
    ingress.drain_batch_into(&mut batch);
    let lost_total: f64 = batch.losses.iter().map(|l| l.duration).sum();
    assert!((lost_total - 0.3).abs() < 0.00001);
    assert!((batch.losses[0].start_time - 40.2).abs() < 0.00001);
    assert!((batch.losses[0].end_time - 40.5).abs() < 0.00001);
    let ts: Vec<f64> = batch.frames.iter().map(|f| f.timestamp).collect();
    assert_eq!(ts, vec![40.0, 40.1]);
    ingress.offer(&[0.75; 320], 16_000.0, 40.5);
    ingress.drain_batch_into(&mut batch);
    assert_eq!(batch.frames.len(), 1);
    assert_eq!(batch.frames[0].samples, vec![0.75; 320]);
    assert_eq!(batch.frames[0].sequence, 6);
    assert!(batch.losses.is_empty());

    let oversized = AudioIngress::new(0.1);
    oversized.offer(&vec![0.1f32; 4_000], 16_000.0, 100.0);
    let lost = oversized.drain_batch();
    assert!(lost.frames.is_empty());
    assert_eq!(
        lost.losses,
        vec![CapturedAudioLoss {
            start_time: 100.0,
            end_time: 100.25,
            duration: 0.25,
        }]
    );
}

#[tokio::test]
async fn short_newest_overflow_resets_without_joining_across_missing_audio() {
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::new(0.04));
    for index in 0..3 {
        ingress.offer(&vec![0.1f32; 320], 16_000.0, origin + (index as f64) / 50.0);
    }
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(9),
        Arc::clone(&ingress),
        Arc::new(FixtureTranscriber {
            calls: AtomicUsize::new(0),
        }),
        origin,
        None,
    ));
    let gaps = Arc::new(Mutex::new(Vec::<AudioDiscontinuity>::new()));
    let segments = Arc::new(Mutex::new(Vec::<TranscriptSegment>::new()));
    let g_c = Arc::clone(&gaps);
    let s_c = Arc::clone(&segments);
    let p_c = Arc::clone(&pipeline);
    let worker = tokio::spawn(async move {
        p_c.run(|ev| match ev {
            TranscriptEvent::Gap(g) => g_c.lock().push(g),
            TranscriptEvent::Upsert(s) | TranscriptEvent::Finalize(s) => s_c.lock().push(s),
            _ => {}
        })
        .await;
    });

    for index in 3..22 {
        for _ in 0..100 {
            if ingress.snapshot().queued_seconds == 0.0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        ingress.offer(&vec![0.1f32; 320], 16_000.0, origin + (index as f64) / 50.0);
    }
    for _ in 0..100 {
        if !segments.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pipeline.stop();
    worker.await.unwrap();

    let first = segments.lock()[0].clone();
    assert!((first.start_time - 0.06).abs() < 0.00001);
    let recorded_gaps = gaps.lock().clone();
    assert_eq!(recorded_gaps.len(), 1);
    assert_eq!(recorded_gaps[0].cause, DiscontinuityCause::Overflow);
    assert!((recorded_gaps[0].dropped_duration() - 0.02).abs() < 0.00001);
}

#[tokio::test]
async fn consecutive_overflows_do_not_relabel_lost_audio_as_device_changes() {
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::new(0.2));
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(9),
        Arc::clone(&ingress),
        Arc::new(FixtureTranscriber {
            calls: AtomicUsize::new(0),
        }),
        origin,
        None,
    );
    let offer_batch = |start: f64| {
        for offset in [0.0, 0.1, 0.2, 0.3] {
            ingress.offer(&[0.1; 1_600], 16_000.0, origin + start + offset);
        }
    };
    offer_batch(0.0);

    let mut overflows = 0;
    let mut gaps = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        pipeline.run(|event| {
            let TranscriptEvent::Gap(gap) = event else {
                return;
            };
            if gap.cause == DiscontinuityCause::Overflow {
                overflows += 1;
                // The previous batch has finished draining. Fill the next one
                // before returning so it contains both resumed frames and a new loss.
                match overflows {
                    1 => offer_batch(0.4),
                    2 => {
                        // This adjacent rejected frame leaves the next drain empty.
                        ingress.offer(&[0.1; 4_800], 16_000.0, origin + 0.8);
                    }
                    3 => {
                        ingress.offer(&[0.1; 1_600], 16_000.0, origin + 1.25);
                        ingress.offer(&[0.1; 400], 8_000.0, origin + 1.35);
                    }
                    _ => panic!("unexpected overflow: {gap:?}"),
                }
            } else if (gap.start_time - 1.35).abs() < 0.00001 {
                pipeline.stop();
            }
            gaps.push(gap);
        }),
    )
    .await
    .expect("sample-rate change should finish the test");

    let expected = [
        (DiscontinuityCause::Overflow, 0.2, 0.4),
        (DiscontinuityCause::Overflow, 0.6, 0.8),
        (DiscontinuityCause::Overflow, 0.8, 1.1),
        (DiscontinuityCause::DeviceChanged, 1.1, 1.25),
        (DiscontinuityCause::DeviceChanged, 1.35, 1.35),
    ];
    assert_eq!(gaps.len(), expected.len(), "{gaps:?}");
    for (gap, (cause, start, end)) in gaps.iter().zip(expected) {
        assert_eq!(gap.cause, cause);
        assert!((gap.start_time - start).abs() < 0.00001, "{gap:?}");
        assert!((gap.end_time - end).abs() < 0.00001, "{gap:?}");
    }
    assert!((pipeline.snapshot().dropped_seconds - 0.7).abs() < 0.00001);
}

#[tokio::test]
async fn window_boundary_keeps_tail_of_nondivisible_native_frame() {
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(2),
        Arc::clone(&ingress),
        Arc::new(FixtureTranscriber {
            calls: AtomicUsize::new(0),
        }),
        origin,
        None,
    ));
    let gaps = Arc::new(Mutex::new(Vec::<AudioDiscontinuity>::new()));
    let segments = Arc::new(Mutex::new(Vec::<TranscriptSegment>::new()));
    let g_c = Arc::clone(&gaps);
    let s_c = Arc::clone(&segments);
    let p_c = Arc::clone(&pipeline);
    let worker = tokio::spawn(async move {
        p_c.run(|ev| match ev {
            TranscriptEvent::Gap(g) => g_c.lock().push(g),
            TranscriptEvent::Upsert(s) | TranscriptEvent::Finalize(s) => s_c.lock().push(s),
            _ => {}
        })
        .await;
    });

    for index in 0..250usize {
        ingress.offer(
            &vec![0.1f32; 1_024],
            16_000.0,
            origin + ((index * 1_024) as f64) / 16_000.0,
        );
        if index % 10 == 9 {
            for _ in 0..100 {
                if ingress.snapshot().queued_seconds == 0.0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }
    for _ in 0..200 {
        if pipeline.snapshot().analysis_seconds >= 16.0 - 0.00001 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pipeline.stop();
    worker.await.unwrap();

    let segs = segments.lock().clone();
    let final_seg = segs
        .iter()
        .find(|s| s.finality == TranscriptFinality::Final)
        .expect("final segment");
    let continuation = segs
        .iter()
        .find(|s| s.sequence == final_seg.sequence + 1)
        .expect("continuation");
    assert!((final_seg.end_time - 15.0).abs() < 0.00001);
    assert!((continuation.start_time - 15.0).abs() < 0.00001);
    assert!((pipeline.snapshot().analysis_seconds - 16.0).abs() < 0.00001);
    assert!(gaps.lock().is_empty());
    assert_eq!(ingress.snapshot().dropped_seconds, 0.0);
    assert_eq!(pipeline.snapshot().retained_batch_seconds, 0.0);
}

#[tokio::test]
async fn stopped_source_keeps_one_summary_with_final_ingress_counters() {
    let session_id = Uuid::new_v4();
    let ingress = Arc::new(AudioIngress::new(0.02));
    for index in 0..4 {
        ingress.offer(&vec![0.0f32; 320], 16_000.0, (index as f64) / 50.0);
    }
    let expected = ingress.snapshot();
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(7),
        Arc::clone(&ingress),
        Arc::new(FixtureTranscriber {
            calls: AtomicUsize::new(0),
        }),
        0.0,
        Some(session_id),
    );
    pipeline.stop();
    pipeline.stop();
    let summaries: Vec<_> = FREELY_LOG
        .snapshot()
        .events
        .into_iter()
        .filter(|e| e.name == DiagnosticName::SourceSummary && e.scope.session == Some(session_id))
        .collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].fields["frames"],
        expected.received_frames.to_string()
    );
    assert_eq!(
        summaries[0].fields["droppedSeconds"],
        expected.dropped_seconds.to_string()
    );
    assert_eq!(summaries[0].scope.source, Some(AudioSource::SystemAudio));
}
