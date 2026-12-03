use super::SourcePipeline;
use crate::ingress::{AudioIngress, AudioIngressBatch, CapturedAudio, CapturedAudioLoss};
use freely_core::{
    AudioDiscontinuity, AudioSource, DiscontinuityCause, SegmentId, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment,
};
use freely_stt::{CloudSpeechError, SttError};
use std::{
    collections::HashMap,
    future::{poll_fn, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    task::Poll,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch, Notify},
    time::{self, MissedTickBehavior},
};
use uuid::Uuid;

pub type SpeechStreamFuture<'a> = Pin<Box<dyn Future<Output = Result<(), SttError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamingSpeechSource {
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub session_id: Option<Uuid>,
}

pub enum StreamingSpeechInput {
    /// One newly captured native-rate mono frame. Timestamp is in session-relative seconds.
    Audio(CapturedAudio),
    /// Reset the recognizer and use the next audio frame's timestamp to rebase its clock.
    /// The reset point may be known before the duration of the break is known.
    Discontinuity(AudioDiscontinuity),
    /// Finalize the preceding utterance while keeping the source and connection open.
    Finalize,
}

pub trait StreamingSpeechTranscribing: Send + Sync {
    /// Open and drive one source connection. The returned future must own the connection.
    /// Dropping it cancels open, pending I/O and any adapter workers. Do not detach workers.
    /// Any automatic reconnect must preserve the selected recipient and must never replay audio.
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_>;
}

pub struct StreamingSpeechIo {
    input: mpsc::Receiver<StreamingSpeechInput>,
    output: StreamingSpeechOutput,
}

pub struct StreamingSpeechOutput {
    source: StreamingSpeechSource,
    reliable: mpsc::Sender<TranscriptEvent>,
    partial: watch::Sender<Option<TranscriptSegment>>,
    cancelled: Arc<AtomicBool>,
    ingress: Arc<AudioIngress>,
}

impl StreamingSpeechIo {
    /// The input queue holds at most two capture frames or controls. Publish before awaiting
    /// more commands if the remote protocol requires reading events while it is idle.
    pub async fn next_input(&mut self) -> Option<StreamingSpeechInput> {
        self.input.recv().await
    }

    pub async fn publish(&self, event: TranscriptEvent) -> Result<(), SttError> {
        self.output.publish(event).await
    }

    /// Run a transport's writer and reader concurrently when writes can block on the peer.
    pub fn split(self) -> (mpsc::Receiver<StreamingSpeechInput>, StreamingSpeechOutput) {
        (self.input, self.output)
    }
}

impl StreamingSpeechOutput {
    /// Check before each provider write, including after a previously pending I/O operation.
    pub fn is_cancelled(&self) -> bool {
        source_is_cancelled(&self.cancelled, &self.ingress)
    }

    /// An owned cancellation check for a transport body polled outside its provider task.
    pub fn cancellation_check(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let cancelled = Arc::clone(&self.cancelled);
        let ingress = Arc::clone(&self.ingress);
        move || source_is_cancelled(&cancelled, &ingress)
    }

    /// Segment IDs are stable and sequences increase with source time, including across reconnects.
    /// Use increasing revisions for updates, finalizations, corrections and retractions.
    /// Intermediate results share one slot. Terminal changes await room in a bounded queue.
    pub async fn publish(&self, event: TranscriptEvent) -> Result<(), SttError> {
        if self.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let terminal_id = match &event {
            TranscriptEvent::Upsert(s)
            | TranscriptEvent::Insert(s)
            | TranscriptEvent::Update(s)
            | TranscriptEvent::Finalize(s)
            | TranscriptEvent::Revise(s) => {
                if !self.accepts(s.source, s.stream_epoch) {
                    return Ok(());
                }
                if s.text.len() > 64 * 1_024 {
                    return Err(SttError::InferenceFailed(
                        "streaming transcript segment too large".into(),
                    ));
                }
                if s.finality == TranscriptFinality::Partial {
                    self.partial.send_if_modified(|pending| {
                        if pending
                            .as_ref()
                            .is_some_and(|old| old.id == s.id && old.revision >= s.revision)
                        {
                            return false;
                        }
                        *pending = Some(s.clone());
                        true
                    });
                    return Ok(());
                }
                Some((s.id, s.revision))
            }
            TranscriptEvent::Retract {
                id,
                source,
                stream_epoch,
                revision,
                ..
            } => {
                if !self.accepts(*source, *stream_epoch) {
                    return Ok(());
                }
                Some((*id, *revision))
            }
            TranscriptEvent::Gap(gap) => {
                if !self.accepts(gap.source, gap.stream_epoch) {
                    return Ok(());
                }
                None
            }
        };
        if let Some((id, revision)) = terminal_id {
            self.partial.send_if_modified(|pending| {
                let superseded = matches!(pending, Some(segment)
                    if segment.id == id && segment.revision <= revision);
                if superseded {
                    *pending = None;
                }
                superseded
            });
        }
        self.reliable
            .send(event)
            .await
            .map_err(|_| SttError::Cancelled)
    }

    fn accepts(&self, source: AudioSource, stream_epoch: SourceEpoch) -> bool {
        self.source.source == source && self.source.stream_epoch == stream_epoch
    }
}

fn source_is_cancelled(cancelled: &AtomicBool, ingress: &AudioIngress) -> bool {
    cancelled.load(Ordering::Acquire) || !ingress.is_accepting()
}

struct StreamingSpeechQueues {
    input: mpsc::Sender<StreamingSpeechInput>,
    local_events: mpsc::Sender<TranscriptEvent>,
    reliable: mpsc::Receiver<TranscriptEvent>,
    partial: watch::Receiver<Option<TranscriptSegment>>,
}

impl StreamingSpeechQueues {
    fn new(
        source: StreamingSpeechSource,
        cancelled: Arc<AtomicBool>,
        ingress: Arc<AudioIngress>,
    ) -> (Self, StreamingSpeechIo) {
        let (input, receive_input) = mpsc::channel(2);
        let (reliable, receive_reliable) = mpsc::channel(32);
        let (partial, receive_partial) = watch::channel(None);
        (
            Self {
                input,
                local_events: reliable.clone(),
                reliable: receive_reliable,
                partial: receive_partial,
            },
            StreamingSpeechIo {
                input: receive_input,
                output: StreamingSpeechOutput {
                    source,
                    reliable,
                    partial,
                    cancelled,
                    ingress,
                },
            },
        )
    }
}

const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(20);

enum StreamingFailure {
    Capture(String),
    Transport,
    Cloud(CloudSpeechError),
    Cancelled,
}

#[derive(Default)]
struct CaptureBoundary {
    last_frame: Option<(u64, f64, f64)>,
    reported_loss_end: Option<f64>,
    reset_since_frame: bool,
}

impl CaptureBoundary {
    fn note_overflow(&mut self, end: f64) {
        self.reported_loss_end = Some(self.reported_loss_end.unwrap_or(end).max(end));
        self.reset_since_frame = true;
    }

    fn gap_before(&mut self, frame: &CapturedAudio) -> Option<(f64, DiscontinuityCause)> {
        let next = (
            frame.sequence,
            frame.timestamp + frame.duration(),
            frame.sample_rate,
        );
        let previous = self.last_frame.replace(next);
        let reported_loss_end = self.reported_loss_end.take();
        let already_reset = std::mem::take(&mut self.reset_since_frame);
        // The ingress can coalesce noncontiguous dropped frames in one notification. Preserve
        // surviving frames inside that interval and recognize the loss only once.
        if reported_loss_end.is_some_and(|end| end > next.1) {
            self.reported_loss_end = reported_loss_end;
        }
        let (sequence, previous_end, sample_rate) = previous?;
        let after_reported_loss = reported_loss_end.is_some_and(|end| end > previous_end);
        let boundary = if let Some(end) = reported_loss_end {
            previous_end.max(end.min(frame.timestamp))
        } else {
            previous_end
        };
        let format_changed = (sample_rate - frame.sample_rate).abs() > 1e-6;
        let missing_sequence = sequence.wrapping_add(1) != frame.sequence;
        if format_changed
            || (missing_sequence && !after_reported_loss)
            || (frame.timestamp - boundary).abs() > 0.08
        {
            Some((boundary, DiscontinuityCause::DeviceChanged))
        } else if missing_sequence && !already_reset {
            // Coalesced loss ranges can contain surviving frames. Reset at the next actual break.
            Some((previous_end, DiscontinuityCause::Overflow))
        } else {
            None
        }
    }
}

impl SourcePipeline {
    pub(super) fn streaming_cancelled(&self) -> bool {
        source_is_cancelled(&self.cancelled, &self.ingress)
    }

    pub(super) async fn run_streaming(
        &self,
        transcriber: &dyn StreamingSpeechTranscribing,
        finalize: &Notify,
        on_event: &mut (impl FnMut(TranscriptEvent) + Send),
    ) {
        if self.streaming_cancelled() {
            self.stop();
            return;
        }

        let source = StreamingSpeechSource {
            source: self.source,
            stream_epoch: self.stream_epoch,
            session_id: self.session_id,
        };
        let (mut queues, adapter_io) =
            StreamingSpeechQueues::new(source, self.cancel_token(), self.ingress.clone());
        let mut open_partials = HashMap::new();
        let mut terminal_sequence = None;
        let failure = {
            let mut transport = transcriber.open(source, adapter_io);
            let drive_transport = poll_fn(|cx| {
                if self.streaming_cancelled() {
                    return Poll::Ready(Err(SttError::Cancelled));
                }
                transport.as_mut().poll(cx)
            });
            let capture = self.forward_capture(finalize, &queues.input, &queues.local_events);
            tokio::pin!(drive_transport, capture);
            let source_stopped = async {
                loop {
                    if self.streaming_cancelled() {
                        break StreamingFailure::Cancelled;
                    }
                    if let Some(failure) = self.ingress.snapshot().failure {
                        break StreamingFailure::Capture(failure);
                    }
                    time::sleep(CAPTURE_POLL_INTERVAL).await;
                }
            };
            tokio::pin!(source_stopped);
            let failure = loop {
                tokio::select! {
                    biased;
                    error = &mut source_stopped => break error,
                    Some(event) = queues.reliable.recv() => {
                        if self.streaming_cancelled() {
                            break StreamingFailure::Cancelled;
                        }
                        emit_reliable(event, &mut open_partials, &mut terminal_sequence, on_event);
                    }
                    Ok(()) = queues.partial.changed() => {
                        if self.streaming_cancelled() {
                            break StreamingFailure::Cancelled;
                        }
                        let segment = queues.partial.borrow_and_update().as_ref().cloned();
                        if let Some(segment) = segment {
                            const MAX_OPEN_PARTIALS: usize = 32;
                            if terminal_sequence.is_some_and(|sequence| segment.sequence <= sequence) {
                                continue;
                            }
                            if let Some(previous) = open_partials.get(&segment.id) {
                                if previous.1 >= segment.revision {
                                    continue;
                                }
                            } else if open_partials.len() >= MAX_OPEN_PARTIALS {
                                continue;
                            }
                            open_partials.insert(segment.id, (segment.sequence, segment.revision));
                            on_event(TranscriptEvent::Upsert(segment));
                        }
                    }
                    error = &mut capture => break error,
                    outcome = &mut drive_transport => break match outcome {
                        Err(SttError::CloudSpeech(error)) => StreamingFailure::Cloud(error),
                        _ => StreamingFailure::Transport,
                    },
                }
            };
            failure
        };
        // An adapter can enqueue its last final and return on the same poll.
        while !self.streaming_cancelled() {
            let Ok(event) = queues.reliable.try_recv() else {
                break;
            };
            emit_reliable(event, &mut open_partials, &mut terminal_sequence, on_event);
        }
        if !self.streaming_cancelled() {
            for (id, (sequence, revision)) in open_partials {
                if let Some(revision) = revision.checked_add(1) {
                    on_event(TranscriptEvent::Retract {
                        id,
                        source: self.source,
                        stream_epoch: self.stream_epoch,
                        revision,
                        sequence: Some(sequence),
                    });
                }
            }
            self.record_streaming_failure(failure, on_event);
        }
        self.stop();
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
        let mut timeline = CaptureBoundary::default();
        loop {
            let flush = tokio::select! {
                () = finalize.notified() => true,
                _ = poll.tick() => false,
            };
            if self.streaming_cancelled() {
                return StreamingFailure::Cancelled;
            }
            self.ingress.drain_batch_into(&mut batch);
            let mut losses = batch.losses.drain(..).peekable();
            self.inner.lock().metrics.retained_batch_seconds =
                batch.frames.iter().map(CapturedAudio::duration).sum();
            for frame in &mut batch.frames {
                while losses
                    .peek()
                    .is_some_and(|loss| loss.start_time <= frame.timestamp)
                {
                    if !self
                        .forward_overflow(losses.next().unwrap(), &mut timeline, input, output)
                        .await
                    {
                        return StreamingFailure::Transport;
                    }
                }
                let timestamp = frame.timestamp - self.session_origin;
                if !(-1.0..=self.elapsed() + 1.0).contains(&timestamp) {
                    return StreamingFailure::Capture(
                        "The source clock does not match the session timeline. Resume the source."
                            .into(),
                    );
                }
                let duration = frame.duration();
                let mut frame = std::mem::take(frame);
                frame.timestamp = timestamp;
                if let Some((boundary, cause)) = timeline.gap_before(&frame) {
                    let gap = self.streaming_gap(
                        boundary.min(timestamp),
                        boundary.max(timestamp),
                        cause,
                        None,
                    );
                    if cause != DiscontinuityCause::Overflow
                        && output
                            .send(TranscriptEvent::Gap(gap.clone()))
                            .await
                            .is_err()
                    {
                        return StreamingFailure::Transport;
                    }
                    if input
                        .send(StreamingSpeechInput::Discontinuity(gap))
                        .await
                        .is_err()
                    {
                        return StreamingFailure::Transport;
                    }
                }
                self.record_streamed_frame(&frame);
                if self.streaming_cancelled() {
                    return StreamingFailure::Cancelled;
                }
                if input
                    .send(StreamingSpeechInput::Audio(frame))
                    .await
                    .is_err()
                {
                    return StreamingFailure::Transport;
                }
                let mut inner = self.inner.lock();
                inner.metrics.retained_batch_seconds =
                    (inner.metrics.retained_batch_seconds - duration).max(0.0);
            }
            for loss in losses {
                if !self
                    .forward_overflow(loss, &mut timeline, input, output)
                    .await
                {
                    return StreamingFailure::Transport;
                }
            }
            if flush && input.send(StreamingSpeechInput::Finalize).await.is_err() {
                return StreamingFailure::Transport;
            }
        }
    }

    async fn forward_overflow(
        &self,
        loss: CapturedAudioLoss,
        timeline: &mut CaptureBoundary,
        input: &mpsc::Sender<StreamingSpeechInput>,
        output: &mpsc::Sender<TranscriptEvent>,
    ) -> bool {
        let start = loss.start_time - self.session_origin;
        let end = loss.end_time - self.session_origin;
        let gap = self.streaming_gap(
            start,
            end,
            DiscontinuityCause::Overflow,
            Some(loss.duration),
        );
        let reset = self.streaming_gap(start, start, DiscontinuityCause::Overflow, None);
        timeline.note_overflow(end);
        output.send(TranscriptEvent::Gap(gap)).await.is_ok()
            && input
                .send(StreamingSpeechInput::Discontinuity(reset))
                .await
                .is_ok()
    }

    fn streaming_gap(
        &self,
        start: f64,
        end: f64,
        cause: DiscontinuityCause,
        lost_duration: Option<f64>,
    ) -> AudioDiscontinuity {
        let start_time = start.max(0.0);
        let end_time = end.max(0.0);
        AudioDiscontinuity {
            source: self.source,
            stream_epoch: self.stream_epoch,
            start_time,
            end_time,
            cause,
            lost_duration: lost_duration.map(|duration| duration.min(end_time - start_time)),
        }
    }

    fn record_streamed_frame(&self, frame: &CapturedAudio) {
        let mut inner = self.inner.lock();
        inner.metrics.sample_rate = frame.sample_rate;
        inner.metrics.last_audio_at = Some(self.elapsed());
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
        on_event(TranscriptEvent::Gap(
            self.streaming_gap(start, end, cause, None),
        ));
    }
}

fn emit_reliable(
    event: TranscriptEvent,
    open_partials: &mut HashMap<SegmentId, (u64, u64)>,
    terminal_sequence: &mut Option<u64>,
    on_event: &mut impl FnMut(TranscriptEvent),
) {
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
        let previous = open_partials.get(&id).copied();
        if previous.is_none_or(|(_, prior_revision)| revision > prior_revision) {
            let sequence = sequence.or_else(|| previous.map(|(sequence, _)| sequence));
            if let Some(sequence) = sequence {
                *terminal_sequence =
                    Some(terminal_sequence.map_or(sequence, |old| old.max(sequence)));
            }
            open_partials.remove(&id);
        }
    }
    on_event(event);
}
