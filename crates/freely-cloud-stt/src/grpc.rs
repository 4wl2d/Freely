//! Common ownership for bidirectional speech RPCs.
//!
//! The source owns the producer. Tonic polls the request stream separately,
//! so both sides check consent and an unfinished RPC is cancelled on drop.

use crate::pcm::CHUNK_BYTES;
use freely_audio::StreamingSpeechOutput;
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream, Stream};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::mpsc, time};
use tonic::{CancellationHandle, Code};

const WRITE_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) fn classify(code: Code) -> CloudSpeechError {
    match code {
        Code::Unauthenticated | Code::PermissionDenied => CloudSpeechError::Authentication,
        Code::ResourceExhausted => CloudSpeechError::RateLimited,
        Code::DeadlineExceeded => CloudSpeechError::TimedOut,
        Code::Cancelled => CloudSpeechError::Disconnected,
        Code::Unavailable | Code::Internal | Code::Aborted => CloudSpeechError::Unavailable,
        Code::InvalidArgument
        | Code::NotFound
        | Code::FailedPrecondition
        | Code::OutOfRange
        | Code::Unimplemented => CloudSpeechError::Rejected,
        _ => CloudSpeechError::Protocol,
    }
}

/// Own this guard across both the initial header wait and the response body.
pub(super) struct CancelRpc(Option<CancellationHandle>);

impl CancelRpc {
    pub(super) fn new(handle: CancellationHandle) -> Self {
        Self(Some(handle))
    }
}

impl Drop for CancelRpc {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.cancel();
        }
    }
}

/// Emit configuration once. Only count samples that the request encoder takes
/// for this RPC. Queued or revoked PCM cannot justify a transcript timestamp.
pub(super) fn stream_requests<T: Send + 'static>(
    options: T,
    audio: fn(Vec<u8>) -> T,
    receive: mpsc::Receiver<Vec<u8>>,
    sent_samples: Arc<AtomicU64>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> impl Stream<Item = T> + Send + 'static {
    stream::unfold(
        (Some(options), receive, sent_samples, cancelled),
        move |(options, mut receive, sent_samples, cancelled)| async move {
            if cancelled() {
                return None;
            }
            if let Some(options) = options {
                return Some((options, (None, receive, sent_samples, cancelled)));
            }
            let pcm = receive.recv().await?;
            if cancelled() {
                return None;
            }
            sent_samples.fetch_add((pcm.len() / 2) as u64, Ordering::Release);
            Some((audio(pcm), (None, receive, sent_samples, cancelled)))
        },
    )
}

/// Accumulates 100 ms of PCM per request. Dropping the only sender half-closes
/// the RPC, allowing the provider to return its last final transcript.
pub(super) struct AudioUpload<'a> {
    sender: mpsc::Sender<Vec<u8>>,
    pending: Vec<u8>,
    output: &'a StreamingSpeechOutput,
}

impl<'a> AudioUpload<'a> {
    pub(super) fn new(sender: mpsc::Sender<Vec<u8>>, output: &'a StreamingSpeechOutput) -> Self {
        Self {
            sender,
            pending: Vec::with_capacity(CHUNK_BYTES),
            output,
        }
    }

    pub(super) async fn append(&mut self, mut pcm: &[u8]) -> Result<(), SttError> {
        while !pcm.is_empty() {
            let count = (CHUNK_BYTES - self.pending.len()).min(pcm.len());
            self.pending.extend_from_slice(&pcm[..count]);
            pcm = &pcm[count..];
            if self.pending.len() == CHUNK_BYTES {
                self.flush().await?;
            }
        }
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<(), SttError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let permit = time::timeout(WRITE_TIMEOUT, self.sender.reserve())
            .await
            .map_err(|_| CloudSpeechError::TimedOut)?
            .map_err(|_| CloudSpeechError::Disconnected)?;
        if self.output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        permit.send(std::mem::replace(
            &mut self.pending,
            Vec::with_capacity(CHUNK_BYTES),
        ));
        Ok(())
    }
}
