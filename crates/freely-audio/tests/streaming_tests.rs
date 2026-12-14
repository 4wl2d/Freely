mod support;

use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, CapturedAudio, SourcePipeline, SpeechStreamFuture,
    StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::{
    AudioSource, DiscontinuityCause, SegmentId, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use freely_stt::SttError;
use std::future::pending;
use std::sync::{atomic::Ordering, Arc};
use std::time::Duration;
use support::{next, spawn_pipeline};
use tokio::{
    sync::{mpsc, oneshot, Notify},
    time::timeout,
};

struct Script {
    frames: mpsc::UnboundedSender<CapturedAudio>,
    segment: TranscriptSegment,
    tail: SegmentId,
}

impl StreamingSpeechTranscribing for Script {
    fn open(
        &self,
        source: StreamingSpeechSource,
        mut io: StreamingSpeechIo,
    ) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            assert_eq!(source.source, self.segment.source);
            assert_eq!(source.stream_epoch, self.segment.stream_epoch);
            loop {
                match io.next_input().await.unwrap() {
                    StreamingSpeechInput::Audio(frame) => {
                        let sequence = frame.sequence;
                        self.frames.send(frame).unwrap();
                        if sequence == 2 {
                            let mut stale = self.segment.clone();
                            stale.stream_epoch = SourceEpoch::new(1);
                            stale.finality = TranscriptFinality::Final;
                            io.publish(TranscriptEvent::Finalize(stale)).await?;
                            for revision in [1, 3, 2] {
                                let mut interim = self.segment.clone();
                                interim.revision = revision;
                                io.publish(TranscriptEvent::Upsert(interim)).await?;
                            }
                            let mut earlier = self.segment.clone();
                            earlier.id = SegmentId::new();
                            earlier.sequence = 0;
                            earlier.finality = TranscriptFinality::Final;
                            io.publish(TranscriptEvent::Finalize(earlier)).await?;
                        } else if sequence == 3 {
                            let mut tail = self.segment.clone();
                            tail.id = self.tail;
                            tail.sequence = 2;
                            io.publish(TranscriptEvent::Upsert(tail)).await?;
                        }
                    }
                    StreamingSpeechInput::Finalize => {
                        let mut segment = self.segment.clone();
                        segment.finality = TranscriptFinality::Final;
                        segment.revision = 4;
                        io.publish(TranscriptEvent::Finalize(segment.clone()))
                            .await?;
                        segment.revision = 5;
                        io.publish(TranscriptEvent::Revise(segment)).await?;
                        io.publish(TranscriptEvent::Retract {
                            id: self.segment.id,
                            source: self.segment.source,
                            stream_epoch: self.segment.stream_epoch,
                            revision: 6,
                            sequence: Some(self.segment.sequence),
                        })
                        .await?;
                        return Err(SttError::InferenceFailed("fixture disconnect".into()));
                    }
                    StreamingSpeechInput::Discontinuity(_) => panic!("contiguous audio"),
                }
            }
        })
    }
}

#[tokio::test]
async fn sends_only_new_native_audio_and_prioritizes_terminal_transcript_events() {
    let origin = monotonic_uptime_seconds() - 0.1;
    let ingress = Arc::new(AudioIngress::default());
    let (send, mut frames) = mpsc::unbounded_channel();
    let tail = SegmentId::new();
    let segment = TranscriptSegment {
        id: SegmentId::new(),
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::new(2),
        sequence: 1,
        start_time: 0.0,
        end_time: 0.02,
        text: "Как проверить задержку?".into(),
        confidence: None,
        finality: TranscriptFinality::Partial,
        revision: 1,
    };
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        segment.source,
        segment.stream_epoch,
        ingress.clone(),
        Arc::new(Script {
            frames: send,
            segment: segment.clone(),
            tail,
        }),
        origin,
        None,
    ));
    ingress.offer(&[0.25; 480], 48_000.0, origin);
    ingress.offer(&[0.5; 480], 48_000.0, origin + 0.01);
    let (worker, mut events) = spawn_pipeline(&pipeline);
    for (index, sample) in [0.25, 0.5].into_iter().enumerate() {
        let frame = next(&mut frames).await;
        assert_eq!(frame.sequence, (index + 1) as u64);
        assert!((frame.timestamp - index as f64 / 100.0).abs() < 1e-8);
        assert_eq!(frame.sample_rate, 48_000.0);
        assert_eq!(frame.samples, vec![sample; 480]);
    }
    assert!(matches!(next(&mut events).await, TranscriptEvent::Finalize(s) if s.sequence == 0));
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Upsert(s) if s.id == segment.id && s.revision == 3)
    );
    ingress.offer(&[0.75; 480], 48_000.0, origin + 0.02);
    assert_eq!(next(&mut frames).await.sequence, 3);
    assert!(matches!(next(&mut events).await, TranscriptEvent::Upsert(s) if s.id == tail));
    assert!(pipeline.finalize_utterance());
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Finalize(s) if s.id == segment.id && s.revision == 4)
    );
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Revise(s) if s.id == segment.id && s.revision == 5)
    );
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Retract { id, revision: 6, .. } if id == segment.id)
    );
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Retract { id, revision: 2, .. } if id == tail)
    );
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Gap(g) if g.cause == DiscontinuityCause::DecodingFailure)
    );
    worker.await.unwrap();
    assert!(frames.try_recv().is_err());
    assert!(events.try_recv().is_err());
    assert!(pipeline.snapshot().failure.is_some());
    assert!(!pipeline.finalize_utterance());
    assert!(!ingress.is_accepting());
}

struct RecordInputs(mpsc::UnboundedSender<StreamingSpeechInput>);

impl StreamingSpeechTranscribing for RecordInputs {
    fn open(
        &self,
        _source: StreamingSpeechSource,
        mut io: StreamingSpeechIo,
    ) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            while let Some(input) = io.next_input().await {
                self.0.send(input).unwrap();
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn forwards_only_the_part_of_a_frame_captured_since_session_start() {
    let origin = monotonic_uptime_seconds();
    let ingress = Arc::new(AudioIngress::default());
    let (send, mut observed) = mpsc::unbounded_channel();
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::LocalUser,
        SourceEpoch::new(4),
        ingress.clone(),
        Arc::new(RecordInputs(send)),
        origin,
        None,
    ));
    ingress.offer(&[0.7; 1_600], 16_000.0, origin - 0.2);
    let mut overlap = vec![0.7; 1_600];
    overlap.extend_from_slice(&[0.5; 800]);
    ingress.offer(&overlap, 16_000.0, origin - 0.1);
    ingress.offer(&[0.25; 320], 16_000.0, origin + 0.05);
    let (worker, mut events) = spawn_pipeline(&pipeline);
    let StreamingSpeechInput::Audio(first) = next(&mut observed).await else {
        panic!("expected the in-session samples");
    };
    assert_eq!(first.sequence, 2);
    assert!(first.timestamp >= 0.0 && first.timestamp < 1e-8);
    assert_eq!(first.samples, vec![0.5; 800]);
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 3));
    pipeline.stop();
    worker.await.unwrap();
    assert!(events.try_recv().is_err());
    assert_eq!(pipeline.snapshot().retained_batch_seconds, 0.0);
}

#[tokio::test]
async fn emits_capture_gap_between_retained_and_resumed_audio_and_finalizes_after_the_batch() {
    let origin = monotonic_uptime_seconds() - 0.2;
    let ingress = Arc::new(AudioIngress::new(0.04));
    let (send, mut observed) = mpsc::unbounded_channel();
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::LocalUser,
        SourceEpoch::new(4),
        ingress.clone(),
        Arc::new(RecordInputs(send)),
        origin,
        None,
    ));
    for index in 0..3 {
        ingress.offer(&[0.5; 320], 16_000.0, origin + index as f64 / 50.0);
    }
    assert!(pipeline.finalize_utterance());
    let (worker, mut events) = spawn_pipeline(&pipeline);
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 1));
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 2));
    let StreamingSpeechInput::Discontinuity(reset) = next(&mut observed).await else {
        panic!("loss must be positioned after retained audio");
    };
    assert_eq!(reset.cause, DiscontinuityCause::Overflow);
    assert!((reset.start_time - 0.04).abs() < 1e-8);
    assert!(matches!(
        next(&mut observed).await,
        StreamingSpeechInput::Finalize
    ));
    let TranscriptEvent::Gap(gap) = next(&mut events).await else {
        panic!("expected a transcript gap");
    };
    assert_eq!(gap.cause, DiscontinuityCause::Overflow);
    assert!((gap.start_time - 0.04).abs() < 1e-8);
    assert!((gap.end_time - 0.06).abs() < 1e-8);
    assert!((gap.dropped_duration() - 0.02).abs() < 1e-8);
    ingress.offer(&[0.5; 320], 16_000.0, origin + 0.06);
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 4));
    pipeline.stop();
    worker.await.unwrap();
    assert!(events.try_recv().is_err(), "no duplicate gap on resumption");
}

#[tokio::test]
async fn coalesced_ingress_loss_resets_the_transport_at_each_actual_break() {
    let origin = monotonic_uptime_seconds() - 0.4;
    let ingress = Arc::new(AudioIngress::new(0.1));
    let (send, mut observed) = mpsc::unbounded_channel();
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::LocalUser,
        SourceEpoch::new(4),
        ingress.clone(),
        Arc::new(RecordInputs(send)),
        origin,
        None,
    ));
    for (at, samples) in [
        (0.0, 320),
        (0.02, 1920),
        (0.14, 320),
        (0.16, 1920),
        (0.28, 320),
    ] {
        ingress.offer(&vec![0.5; samples], 16_000.0, origin + at);
    }
    let (worker, mut events) = spawn_pipeline(&pipeline);
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 1));
    assert!(
        matches!(next(&mut observed).await, StreamingSpeechInput::Discontinuity(g) if (g.start_time - 0.02).abs() < 1e-8)
    );
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 3));
    assert!(
        matches!(next(&mut observed).await, StreamingSpeechInput::Discontinuity(g) if (g.start_time - 0.16).abs() < 1e-8)
    );
    assert!(matches!(next(&mut observed).await, StreamingSpeechInput::Audio(f) if f.sequence == 5));
    assert!(
        matches!(next(&mut events).await, TranscriptEvent::Gap(g) if (g.dropped_duration() - 0.24).abs() < 1e-8)
    );
    pipeline.stop();
    worker.await.unwrap();
    assert!(
        events.try_recv().is_err(),
        "the UI receives one measured loss interval"
    );
}

struct PendingOpen {
    entered: Notify,
    guard: std::sync::Mutex<Option<oneshot::Sender<()>>>,
}

impl StreamingSpeechTranscribing for PendingOpen {
    fn open(
        &self,
        _source: StreamingSpeechSource,
        _io: StreamingSpeechIo,
    ) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            let connection = self.guard.lock().unwrap().take().unwrap();
            self.entered.notify_one();
            pending::<()>().await;
            drop(connection);
            Ok(())
        })
    }
}

#[tokio::test]
async fn aborting_a_running_pipeline_retires_capture_and_transport() {
    let (guard, connection_closed) = oneshot::channel();
    let transport = Arc::new(PendingOpen {
        entered: Notify::new(),
        guard: std::sync::Mutex::new(Some(guard)),
    });
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::LocalUser,
        SourceEpoch::new(1),
        ingress.clone(),
        transport.clone(),
        monotonic_uptime_seconds(),
        None,
    ));
    let (worker, mut events) = spawn_pipeline(&pipeline);
    timeout(Duration::from_secs(2), transport.entered.notified())
        .await
        .unwrap();
    // A second consumer must neither open another connection nor retire
    // the already running one.
    timeout(
        Duration::from_secs(2),
        pipeline.run(|_| panic!("duplicate event")),
    )
    .await
    .unwrap();
    assert!(ingress.is_accepting());
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    assert!(connection_closed.await.is_err());
    assert!(!ingress.is_accepting());
    assert!(!pipeline.finalize_utterance());
    assert!(pipeline.snapshot().failure.is_none());
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn cancellation_drops_pending_transport_and_closes_ingress_without_publishing_a_failure() {
    let (guard, connection_closed) = oneshot::channel();
    let transport = Arc::new(PendingOpen {
        entered: Notify::new(),
        guard: std::sync::Mutex::new(Some(guard)),
    });
    let ingress = Arc::new(AudioIngress::default());
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::LocalUser,
        SourceEpoch::new(1),
        ingress.clone(),
        transport.clone(),
        monotonic_uptime_seconds(),
        None,
    ));
    let (worker, mut events) = spawn_pipeline(&pipeline);
    timeout(Duration::from_secs(2), transport.entered.notified())
        .await
        .unwrap();
    pipeline.cancel_token().store(true, Ordering::Release);
    timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(
        connection_closed.await.is_err(),
        "transport guard survived cancellation"
    );
    assert!(!ingress.is_accepting());
    assert!(pipeline.snapshot().failure.is_none());
    assert!(events.try_recv().is_err());
}
