//! The connection, capture poller and output queues live in the same task.
//! Dropping the run future drops the transport even while a write is blocked.

mod io;

use super::capture::{CaptureStep, CaptureTimeline};
use super::{CaptureStop, SourcePipeline, CAPTURE_POLL_INTERVAL};
use crate::ingress::{AudioIngressBatch, CapturedAudio};
use freely_core::{DiscontinuityCause, SegmentId, TranscriptEvent, TranscriptSegment};
use freely_stt::{CloudSpeechError, SttError};
use std::{collections::HashMap, future::poll_fn, task::Poll};
use tokio::{
    sync::{mpsc, Notify},
    time::{self, MissedTickBehavior},
};

use io::StreamingSpeechQueues;
pub use io::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};

enum StreamingFailure {
    Capture(String),
    Transport,
    Cloud(CloudSpeechError),
    Cancelled,
}

impl SourcePipeline {
    pub(super) async fn run_streaming(
        &self,
        transcriber: &dyn StreamingSpeechTranscribing,
        finalize: &Notify,
        on_event: &mut (impl FnMut(TranscriptEvent) + Send),
    ) {
        let source = StreamingSpeechSource {
            source: self.source,
            stream_epoch: self.stream_epoch,
            session_id: self.session_id,
        };
        let (mut queues, adapter_io) =
            StreamingSpeechQueues::new(source, self.cancel_token(), self.ingress.clone());
        let mut transcript = StreamingTranscript::default();
        let failure = self
            .drive_connection(
                transcriber.open(source, adapter_io),
                finalize,
                &mut queues,
                &mut transcript,
                on_event,
            )
            .await;
        // An adapter can enqueue its last final and return on the same poll.
        while !self.is_cancelled() {
            let Ok(event) = queues.reliable.try_recv() else {
                break;
            };
            transcript.reliable(event, on_event);
        }
        if !self.is_cancelled() {
            transcript.retract_remaining(source, on_event);
            self.record_streaming_failure(failure, on_event);
        }
    }

    async fn drive_connection(
        &self,
        mut transport: SpeechStreamFuture<'_>,
        finalize: &Notify,
        queues: &mut StreamingSpeechQueues,
        transcript: &mut StreamingTranscript,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> StreamingFailure {
        let drive_transport = poll_fn(|cx| {
            if self.is_cancelled() {
                return Poll::Ready(Err(SttError::Cancelled));
            }
            transport.as_mut().poll(cx)
        });
        let capture = self.forward_capture(finalize, &queues.input, &queues.local_events);
        let source_stopped = self.wait_for_capture_stop();
        tokio::pin!(drive_transport, capture, source_stopped);
        loop {
            tokio::select! {
                biased;
                // Cancellation and completed changes take priority over drafts.
                reason = &mut source_stopped => return match reason {
                    CaptureStop::Closed => StreamingFailure::Cancelled,
                    CaptureStop::Failed(error) => StreamingFailure::Capture(error),
                },
                Some(event) = queues.reliable.recv() => {
                    if self.is_cancelled() {
                        return StreamingFailure::Cancelled;
                    }
                    transcript.reliable(event, on_event);
                }
                Ok(()) = queues.partial.changed() => {
                    if self.is_cancelled() {
                        return StreamingFailure::Cancelled;
                    }
                    let segment = queues.partial.borrow_and_update().as_ref().cloned();
                    if let Some(segment) = segment {
                        transcript.partial(segment, on_event);
                    }
                }
                error = &mut capture => return error,
                outcome = &mut drive_transport => return match outcome {
                    Err(SttError::CloudSpeech(error)) => StreamingFailure::Cloud(error),
                    _ => StreamingFailure::Transport,
                },
            }
        }
    }

    async fn forward_capture(
        &self,
        finalize: &Notify,
        input: &mpsc::Sender<StreamingSpeechInput>,
        output: &mpsc::Sender<TranscriptEvent>,
    ) -> StreamingFailure {
        let mut poll = time::interval(CAPTURE_POLL_INTERVAL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut batch = AudioIngressBatch::default();
        let mut timeline = CaptureTimeline::default();
        loop {
            let flush = tokio::select! {
                () = finalize.notified() => true,
                _ = poll.tick() => false,
            };
            if self.is_cancelled() {
                return StreamingFailure::Cancelled;
            }
            for step in timeline.drain(self, &mut batch) {
                if self.is_cancelled() {
                    return StreamingFailure::Cancelled;
                }
                match step {
                    Err(error) => return StreamingFailure::Capture(error.to_string()),
                    Ok(CaptureStep::Break { report, reset }) => {
                        if let Some(gap) = report {
                            if output.send(TranscriptEvent::Gap(gap)).await.is_err() {
                                return StreamingFailure::Transport;
                            }
                        }
                        if input
                            .send(StreamingSpeechInput::Discontinuity(reset))
                            .await
                            .is_err()
                        {
                            return StreamingFailure::Transport;
                        }
                    }
                    Ok(CaptureStep::Audio(frame)) => {
                        let duration = frame.duration();
                        if clip_to_session(frame, self.session_origin) {
                            self.record_frame(frame);
                            let audio = StreamingSpeechInput::Audio(std::mem::take(frame));
                            if input.send(audio).await.is_err() {
                                return StreamingFailure::Transport;
                            }
                        }
                        self.release_retained_audio(duration);
                    }
                }
            }
            if flush && input.send(StreamingSpeechInput::Finalize).await.is_err() {
                return StreamingFailure::Transport;
            }
        }
    }

    fn record_streaming_failure(
        &self,
        failure: StreamingFailure,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) {
        let (message, cause, cloud_failure) = match failure {
            StreamingFailure::Cancelled => return,
            StreamingFailure::Capture(message) => {
                (message, DiscontinuityCause::SourceUnavailable, None)
            }
            StreamingFailure::Transport => (
                "Streaming transcription failed. Resume this source to reconnect.".into(),
                DiscontinuityCause::DecodingFailure,
                None,
            ),
            StreamingFailure::Cloud(error) => (
                error.to_string(),
                DiscontinuityCause::DecodingFailure,
                Some(error),
            ),
        };
        let end = self.elapsed();
        let start = {
            let mut inner = self.inner.lock();
            inner.metrics.failure = Some(message);
            inner.metrics.cloud_failure = cloud_failure;
            inner.metrics.last_audio_at.unwrap_or(end).min(end)
        };
        on_event(TranscriptEvent::Gap(self.gap(start, end, cause, None)));
    }
}

/// A native buffer can straddle the moment the session started. Keep its
/// original timestamps for continuity checks, then withhold pre-session PCM
/// from every provider. Round only within the precision of clock subtraction.
fn clip_to_session(frame: &mut CapturedAudio, origin: f64) -> bool {
    if frame.timestamp >= 0.0 {
        return true;
    }
    let tolerance = f64::EPSILON * origin.abs().max(1.0);
    let skip = ((-frame.timestamp - tolerance) * frame.sample_rate).ceil() as usize;
    if skip >= frame.samples.len() {
        return false;
    }
    frame.samples.drain(..skip);
    frame.timestamp = (frame.timestamp + skip as f64 / frame.sample_rate).max(0.0);
    true
}

/// A disconnected adapter cannot finish partials it has already shown. Bound
/// the number we track and remember the newest terminal sequence across reconnects.
#[derive(Default)]
struct StreamingTranscript {
    open_partials: HashMap<SegmentId, (u64, u64)>,
    terminal_sequence: Option<u64>,
}

impl StreamingTranscript {
    fn partial(&mut self, segment: TranscriptSegment, on_event: &mut impl FnMut(TranscriptEvent)) {
        const MAX_OPEN_PARTIALS: usize = 32;
        if self
            .terminal_sequence
            .is_some_and(|sequence| segment.sequence <= sequence)
        {
            return;
        }
        if let Some(previous) = self.open_partials.get(&segment.id) {
            if previous.1 >= segment.revision {
                return;
            }
        } else if self.open_partials.len() >= MAX_OPEN_PARTIALS {
            return;
        }
        self.open_partials
            .insert(segment.id, (segment.sequence, segment.revision));
        on_event(TranscriptEvent::Upsert(segment));
    }

    fn reliable(&mut self, event: TranscriptEvent, on_event: &mut impl FnMut(TranscriptEvent)) {
        let completed = match &event {
            TranscriptEvent::Upsert(s)
            | TranscriptEvent::Insert(s)
            | TranscriptEvent::Update(s)
            | TranscriptEvent::Finalize(s)
            | TranscriptEvent::Revise(s) => Some((s.id, s.revision, Some(s.sequence))),
            TranscriptEvent::Retract {
                id,
                revision,
                sequence,
                ..
            } => Some((*id, *revision, *sequence)),
            TranscriptEvent::Gap(_) => None,
        };
        if let Some((id, revision, sequence)) = completed {
            let previous = self.open_partials.get(&id).copied();
            if previous.is_none_or(|(_, prior_revision)| revision > prior_revision) {
                let sequence = sequence.or_else(|| previous.map(|(sequence, _)| sequence));
                if let Some(sequence) = sequence {
                    self.terminal_sequence = Some(
                        self.terminal_sequence
                            .map_or(sequence, |old| old.max(sequence)),
                    );
                }
                self.open_partials.remove(&id);
            }
        }
        on_event(event);
    }

    fn retract_remaining(
        self,
        source: StreamingSpeechSource,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) {
        for (id, (sequence, revision)) in self.open_partials {
            if let Some(revision) = revision.checked_add(1) {
                on_event(TranscriptEvent::Retract {
                    id,
                    source: source.source,
                    stream_epoch: source.stream_epoch,
                    revision,
                    sequence: Some(sequence),
                });
            }
        }
    }
}
