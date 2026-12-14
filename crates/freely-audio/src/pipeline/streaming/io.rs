//! Bounded queues shared with streaming adapters. Terminal events are reliable.
//! Intermediate hypotheses use a single coalescing slot.

use crate::ingress::{AudioIngress, CapturedAudio};
use crate::pipeline::source_is_cancelled;
use freely_core::{
    AudioDiscontinuity, AudioSource, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use freely_stt::SttError;
use std::{
    future::Future,
    pin::Pin,
    sync::{atomic::AtomicBool, Arc},
};
use tokio::sync::{mpsc, watch};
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
    /// UTF-8 byte limit for each segment, including intermediate hypotheses.
    pub const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;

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
                if s.text.len() > Self::MAX_TRANSCRIPT_BYTES {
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

pub(super) struct StreamingSpeechQueues {
    pub(super) input: mpsc::Sender<StreamingSpeechInput>,
    pub(super) local_events: mpsc::Sender<TranscriptEvent>,
    pub(super) reliable: mpsc::Receiver<TranscriptEvent>,
    pub(super) partial: watch::Receiver<Option<TranscriptSegment>>,
}

impl StreamingSpeechQueues {
    pub(super) fn new(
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
