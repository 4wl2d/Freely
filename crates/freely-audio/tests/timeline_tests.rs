//! Capture-time accounting for retained, dropped and interrupted audio.

mod support;

use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline, SpeechTranscribing};
use freely_core::{AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent};
use freely_diag::{DiagnosticName, FREELY_LOG};
use freely_stt::{SpeechHypothesis, SttError};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use support::{next, spawn_pipeline};
use uuid::Uuid;

struct FixtureTranscriber;

impl SpeechTranscribing for FixtureTranscriber {
    fn transcribe(
        &self,
        _samples: &[f32],
        _cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        Ok(SpeechHypothesis {
            text: "What is the current source question".to_string(),
            confidence: None,
            token_count: 6,
            processing_ms: 0.5,
        })
    }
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
        Arc::new(FixtureTranscriber),
        origin,
        None,
    ));
    let (worker, mut events) = spawn_pipeline(&pipeline);
    let TranscriptEvent::Gap(gap) = next(&mut events).await else {
        panic!("expected an overflow after the retained prefix")
    };
    assert_eq!(gap.cause, DiscontinuityCause::Overflow);
    assert!((gap.dropped_duration() - 0.02).abs() < 0.00001);
    for index in 3..22 {
        wait_for_drain(&ingress).await;
        ingress.offer(&[0.1; 320], 16_000.0, origin + (index as f64) / 50.0);
    }
    let TranscriptEvent::Upsert(first) = next(&mut events).await else {
        panic!("expected the first partial after the overflow")
    };
    assert!((first.start_time - 0.06).abs() < 0.00001);
    pipeline.stop();
    worker.await.unwrap();
    assert!(events.try_recv().is_err());
}

async fn wait_for_drain(ingress: &AudioIngress) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while ingress.snapshot().queued_seconds > 0.0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("capture was not drained");
}

#[tokio::test]
async fn terminal_failure_starts_after_the_last_reported_loss() {
    let origin = monotonic_uptime_seconds() - 2.0;
    let ingress = Arc::new(AudioIngress::new(0.1));
    ingress.offer(&[0.1; 1_600], 16_000.0, origin);
    ingress.offer(&[0.1; 1_600], 16_000.0, origin + 0.1);
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(1),
        ingress.clone(),
        Arc::new(FixtureTranscriber),
        origin,
        None,
    );
    let mut gaps = vec![];
    let run = pipeline.run(|event| {
        if let TranscriptEvent::Gap(gap) = event {
            if gap.cause == DiscontinuityCause::Overflow {
                ingress.fail("device went away");
            }
            gaps.push(gap);
        }
    });
    tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap();
    let [loss, failure] = gaps.as_slice() else {
        panic!("expected overflow and failure intervals: {gaps:?}")
    };
    assert_eq!(failure.cause, DiscontinuityCause::SourceUnavailable);
    assert_eq!(failure.start_time, loss.end_time);
}

#[tokio::test]
async fn an_overflow_does_not_hide_an_earlier_device_clock_gap() {
    let origin = monotonic_uptime_seconds() - 2.0;
    let ingress = Arc::new(AudioIngress::new(0.2));
    ingress.offer(&[0.1; 1_600], 16_000.0, origin);
    // The device skips 300 ms. Its next oversized frame is dropped separately.
    ingress.offer(&[0.1; 4_800], 16_000.0, origin + 0.4);
    ingress.offer(&[0.1; 1_600], 16_000.0, origin + 0.7);
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(1),
        ingress,
        Arc::new(FixtureTranscriber),
        origin,
        None,
    );
    let mut gaps = vec![];
    let run = pipeline.run(|event| {
        if let TranscriptEvent::Gap(gap) = event {
            if gap.cause == DiscontinuityCause::Overflow {
                pipeline.stop();
            }
            gaps.push(gap);
        }
    });
    tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap();
    let [clock, overflow] = gaps.as_slice() else {
        panic!("expected separate clock and overflow intervals: {gaps:?}")
    };
    assert_eq!(clock.cause, DiscontinuityCause::DeviceChanged);
    assert!((clock.start_time - 0.1).abs() < 1e-8);
    assert!((clock.end_time - 0.4).abs() < 1e-8);
    assert_eq!(clock.end_time, overflow.start_time);
    assert!((overflow.dropped_duration() - 0.3).abs() < 1e-8);
}

#[tokio::test]
async fn consecutive_overflows_do_not_relabel_lost_audio_as_device_changes() {
    let origin = monotonic_uptime_seconds() - 100.0;
    let ingress = Arc::new(AudioIngress::new(0.2));
    let pipeline = SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(9),
        Arc::clone(&ingress),
        Arc::new(FixtureTranscriber),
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
        Arc::new(FixtureTranscriber),
        origin,
        None,
    ));
    let (worker, mut events) = spawn_pipeline(&pipeline);
    for index in 0..250usize {
        ingress.offer(
            &[0.1; 1_024],
            16_000.0,
            origin + ((index * 1_024) as f64) / 16_000.0,
        );
        if index % 10 == 9 {
            wait_for_drain(&ingress).await;
        }
    }
    let final_seg = loop {
        match next(&mut events).await {
            TranscriptEvent::Upsert(_) => {}
            TranscriptEvent::Finalize(segment) => break segment,
            other => panic!("unexpected event {other:?}"),
        }
    };
    let TranscriptEvent::Upsert(continuation) = next(&mut events).await else {
        panic!("expected the continuation");
    };
    assert_eq!(continuation.sequence, final_seg.sequence + 1);
    // A later partial with identical text advances coverage without an event.
    tokio::time::timeout(Duration::from_secs(2), async {
        while pipeline.snapshot().analysis_seconds < 16.0 - 0.00001 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the decoder should consume the complete final frame");
    pipeline.stop();
    worker.await.unwrap();
    assert!(events.try_recv().is_err());
    assert!((final_seg.end_time - 15.0).abs() < 0.00001);
    assert!((continuation.start_time - 15.0).abs() < 0.00001);
    assert!((pipeline.snapshot().analysis_seconds - 16.0).abs() < 0.00001);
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
        Arc::new(FixtureTranscriber),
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
