//! Windowed decoder revisions, recovery and endpoint behavior.

mod support;

#[cfg(feature = "speech-benchmark")]
use freely_audio::BenchmarkDecodeTiming;
use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, SourcePipeline, SpeechTranscribing, SpeechWindow,
};
use freely_core::{AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use support::{next, spawn_pipeline};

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
    let (task, mut received) = spawn_pipeline(&pipeline);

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
    let TranscriptEvent::Upsert(partial) = next(&mut received).await else {
        panic!("expected a partial during speech");
    };
    for frame in speech_frames..speech_frames + silence_frames {
        ingress.offer(
            &[0.0; FRAME_SAMPLES],
            16_000.0,
            origin + frame as f64 / 50.0,
        );
    }
    let TranscriptEvent::Finalize(finalized) = next(&mut received).await else {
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
    let (task, mut received) = spawn_pipeline(&pipeline);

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
            let segment = match next(&mut received).await {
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
        let (task, mut received) = spawn_pipeline(&pipeline);
        ingress.offer(&[0.1; 8_000], 16_000.0, origin);
        let TranscriptEvent::Upsert(partial) = next(&mut received).await else {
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
            next(&mut received).await,
            TranscriptEvent::Retract { id, source, stream_epoch, revision, sequence }
                if id == partial.id && source == partial.source && stream_epoch == partial.stream_epoch
                    && revision == partial.revision + 1 && sequence == Some(partial.sequence)
        ));
        let TranscriptEvent::Gap(gap) = next(&mut received).await else {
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
    let (task, mut received) = spawn_pipeline(&pipeline);
    let offer = |batch: usize| {
        for frame in batch * 25..(batch + 1) * 25 {
            ingress.offer(&[0.1; 320], 16_000.0, origin + frame as f64 / 50.0);
        }
    };

    offer(0);
    let TranscriptEvent::Upsert(partial) = next(&mut received).await else {
        panic!("expected partial before worker loss");
    };
    offer(1);
    assert!(matches!(
        next(&mut received).await,
        TranscriptEvent::Retract { id, revision, .. }
            if id == partial.id && revision == partial.revision + 1
    ));
    let TranscriptEvent::Gap(gap) = next(&mut received).await else {
        panic!("expected a gap for the discarded window");
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert!((gap.start_time - 0.0).abs() < 0.00001);
    assert!((gap.end_time - 1.0).abs() < 0.00001);
    assert!(pipeline.snapshot().failure.is_none());

    offer(2);
    let TranscriptEvent::Upsert(resumed) = next(&mut received).await else {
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
        next(&mut received).await,
        TranscriptEvent::Retract { id, .. } if id == resumed.id
    ));
    assert!(matches!(
        next(&mut received).await,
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

#[test]
fn window_timestamps_describe_only_samples_retained_under_the_cap() {
    let mut window = SpeechWindow::system_default();
    window.append(&[0.0; SpeechWindow::PREROLL_SAMPLES], 0.0);
    window.append(&vec![0.1; SpeechWindow::MAXIMUM_SAMPLES], 0.2);
    assert_eq!(window.samples.len(), SpeechWindow::MAXIMUM_SAMPLES);
    assert!(window.should_finalize());
    assert_eq!(window.speech_end(), window.represented_end());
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

#[tokio::test]
async fn retained_silence_finalizes_its_partial_before_a_later_overflow() {
    let origin = monotonic_uptime_seconds() - 10.0;
    let ingress = Arc::new(AudioIngress::new(0.5));
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(1),
        ingress.clone(),
        Arc::new(ScriptedTranscriber(Mutex::new(VecDeque::from([
            Ok("draft"),
            Ok("finished"),
        ])))),
        origin,
        None,
    );
    ingress.offer(&[0.1; 6_400], 16_000.0, origin);

    let mut events = Vec::new();
    let run = pipeline.run(|event| {
        match &event {
            TranscriptEvent::Upsert(_) => {
                // Ingress keeps this endpoint and drops only the *next* frame.
                ingress.offer(&[0.0; 7_360], 16_000.0, origin + 0.4);
                ingress.offer(&[0.1; 1_600], 16_000.0, origin + 0.86);
            }
            TranscriptEvent::Gap(_) => pipeline.stop(),
            _ => {}
        }
        events.push(event);
    });
    tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap();
    let [TranscriptEvent::Upsert(draft), TranscriptEvent::Finalize(finalized), TranscriptEvent::Gap(loss)] =
        events.as_slice()
    else {
        panic!("expected a completed utterance before the gap, got {events:?}");
    };
    assert_eq!(finalized.id, draft.id);
    assert_eq!(finalized.revision, draft.revision + 1);
    assert_eq!(finalized.text, "finished");
    assert_eq!(loss.cause, DiscontinuityCause::Overflow);
    assert!((loss.start_time - 0.86).abs() < 1e-8);
    assert!((loss.dropped_duration() - 0.1).abs() < 1e-8);
}

#[tokio::test]
async fn closing_ingress_alone_stops_a_windowed_pipeline() {
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(1),
        ingress.clone(),
        Arc::new(ScriptedTranscriber(Mutex::default())),
        monotonic_uptime_seconds(),
        None,
    );
    ingress.close();
    tokio::time::timeout(
        Duration::from_secs(1),
        pipeline.run(|_| panic!("unexpected transcript")),
    )
    .await
    .expect("the owner retired the capture source");
    assert!(pipeline.cancel_token().load(Ordering::Acquire));
    assert!(pipeline.snapshot().failure.is_none());
}
