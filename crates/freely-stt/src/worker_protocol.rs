//! Wire contract for the two local speech workers. Both use a one-byte tag,
//! a little-endian request ID (u64) and payload size (u32), followed by PCM
//! or a bounded JSON hypothesis. Native adapters own I/O and process lifetime.
//!
//! Only the explicit-start protocol uses tag 1 for START. It delays model
//! loading until the parent has established process ownership. Preserve both
//! encodings for packaged workers and offline replay clients.

use crate::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::io::{self, Read};
use std::mem::{size_of, size_of_val};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

pub const HEADER_BYTES: usize = 13;
pub const PCM_CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    ImmediateStart,
    ExplicitStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Start = 0,
    Ready = 1,
    Decode = 2,
    Cancel = 3,
    Transcript = 4,
    Cancelled = 5,
    Failed = 6,
    DecodePartial = 7,
}

impl From<SpeechDecodeIntent> for Kind {
    fn from(intent: SpeechDecodeIntent) -> Self {
        match intent {
            SpeechDecodeIntent::Partial => Self::DecodePartial,
            SpeechDecodeIntent::Final => Self::Decode,
        }
    }
}

pub struct Header {
    pub kind: Kind,
    pub id: u64,
    pub length: usize,
}

impl Framing {
    fn tag_offset(self) -> u8 {
        u8::from(self == Self::ExplicitStart)
    }

    pub fn encode(self, kind: Kind, id: u64, length: usize) -> io::Result<[u8; HEADER_BYTES]> {
        if kind == Kind::Start && self == Self::ImmediateStart {
            return Err(invalid_protocol());
        }
        let length = u32::try_from(length).map_err(|_| invalid_protocol())?;
        let mut bytes = [0; HEADER_BYTES];
        bytes[0] = kind as u8 + self.tag_offset();
        bytes[1..9].copy_from_slice(&id.to_le_bytes());
        bytes[9..].copy_from_slice(&length.to_le_bytes());
        Ok(bytes)
    }

    /// Reject bad tags and oversized bodies before any allocation or payload read.
    pub fn decode(self, bytes: [u8; HEADER_BYTES], max_payload: usize) -> io::Result<Header> {
        let length = u32::from_le_bytes(bytes[9..].try_into().unwrap()) as usize;
        if length > max_payload || bytes[0] == 0 {
            return Err(invalid_protocol());
        }
        let kind = match bytes[0] - self.tag_offset() {
            0 => Kind::Start,
            1 => Kind::Ready,
            2 => Kind::Decode,
            3 => Kind::Cancel,
            4 => Kind::Transcript,
            5 => Kind::Cancelled,
            6 => Kind::Failed,
            7 => Kind::DecodePartial,
            _ => return Err(invalid_protocol()),
        };
        Ok(Header {
            kind,
            id: u64::from_le_bytes(bytes[1..9].try_into().unwrap()),
            length,
        })
    }

    pub fn read_header(self, reader: &mut impl Read, limit: usize) -> io::Result<Header> {
        let mut bytes = [0; HEADER_BYTES];
        reader.read_exact(&mut bytes)?;
        self.decode(bytes, limit)
    }

    /// Create a single-request channel. The native control thread reads and
    /// cancels requests independently of the model's blocking prediction call.
    pub fn request_channel(self, max_samples: usize) -> (RequestReader, Decoder) {
        let (send, receive) = mpsc::sync_channel(1);
        let slot = Arc::new(Mutex::new(DecodeSlot::Idle(Vec::new())));
        (
            RequestReader {
                framing: self,
                max_samples,
                send,
                slot: Arc::clone(&slot),
            },
            Decoder { receive, slot },
        )
    }
}

enum RequestKind {
    Decode(SpeechDecodeIntent),
    Cancel,
}

impl Header {
    /// ID zero is reserved for startup. A cancellation for an already completed
    /// request can arrive after the result and must never target the next job.
    fn request(&self, last_id: u64) -> io::Result<RequestKind> {
        match self.kind {
            Kind::Cancel if (1..=last_id).contains(&self.id) && self.length == 0 => {
                Ok(RequestKind::Cancel)
            }
            Kind::Decode | Kind::DecodePartial
                if self.id > last_id
                    && self.length != 0
                    && self.length.is_multiple_of(size_of::<f32>()) =>
            {
                let intent = if self.kind == Kind::Decode {
                    SpeechDecodeIntent::Final
                } else {
                    SpeechDecodeIntent::Partial
                };
                Ok(RequestKind::Decode(intent))
            }
            _ => Err(invalid_protocol()),
        }
    }
}

/// Convert one chunk at a time so a full input window never needs a second
/// window-sized byte buffer. The caller can check cancellation between writes.
pub fn write_pcm(
    samples: &[f32],
    mut write_all: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut bytes = [0; PCM_CHUNK_BYTES];
    for chunk in samples.chunks(PCM_CHUNK_BYTES / size_of::<f32>()) {
        let body = &mut bytes[..size_of_val(chunk)];
        for (encoded, sample) in body.as_chunks_mut::<4>().0.iter_mut().zip(chunk) {
            *encoded = sample.to_le_bytes();
        }
        write_all(body)?;
    }
    Ok(())
}

/// Read the bounded, aligned payload of a validated decode request.
fn read_pcm(reader: &mut impl Read, length: usize, samples: &mut Vec<f32>) -> io::Result<()> {
    let mut bytes = [0; PCM_CHUNK_BYTES];
    let mut remaining = length;
    while remaining > 0 {
        let count = remaining.min(bytes.len());
        let body = &mut bytes[..count];
        reader.read_exact(body)?;
        samples.extend(
            body.as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes),
        );
        remaining -= count;
    }
    Ok(())
}

struct DecodeJob {
    id: u64,
    samples: Vec<f32>,
    intent: SpeechDecodeIntent,
    cancelled: Arc<AtomicBool>,
}

// Exactly one PCM allocation moves from the control thread to inference and
// back. The mutex never spans a read, a prediction or clearing the samples.
enum DecodeSlot {
    Idle(Vec<f32>),
    Running { id: u64, cancelled: Arc<AtomicBool> },
}

impl DecodeSlot {
    fn cancel(&self, request: Option<u64>) {
        if let Self::Running { id, cancelled } = self {
            if request.is_none_or(|request| request == *id) {
                cancelled.store(true, Ordering::Release);
            }
        }
    }
}

/// The control thread owns this half of the worker channel.
pub struct RequestReader {
    framing: Framing,
    max_samples: usize,
    send: mpsc::SyncSender<DecodeJob>,
    slot: Arc<Mutex<DecodeSlot>>,
}

impl RequestReader {
    /// Cancel outstanding work before closing the channel on EOF or protocol failure.
    pub fn read_from(self, mut reader: impl Read) -> io::Result<()> {
        let result = self.read_requests(&mut reader);
        self.slot.lock().cancel(None);
        result
    }

    fn read_requests(&self, reader: &mut impl Read) -> io::Result<()> {
        let limit = self
            .max_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(invalid_protocol)?;
        let mut last_id = 0;
        loop {
            let header = self.framing.read_header(reader, limit)?;
            match header.request(last_id)? {
                RequestKind::Decode(intent) => {
                    let mut samples = match &mut *self.slot.lock() {
                        DecodeSlot::Idle(buffer) => std::mem::take(buffer),
                        DecodeSlot::Running { .. } => return Err(invalid_protocol()),
                    };
                    last_id = header.id;
                    // Allocate on the first valid request. Window lengths grow
                    // and shrink on every utterance, but the model limit is fixed.
                    samples.clear();
                    samples
                        .try_reserve_exact(self.max_samples)
                        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
                    read_pcm(reader, header.length, &mut samples)?;
                    let cancelled = Arc::new(AtomicBool::new(false));
                    *self.slot.lock() = DecodeSlot::Running {
                        id: header.id,
                        cancelled: Arc::clone(&cancelled),
                    };
                    self.send
                        .try_send(DecodeJob {
                            id: header.id,
                            samples,
                            intent,
                            cancelled,
                        })
                        .map_err(|_| invalid_protocol())?;
                }
                RequestKind::Cancel => self.slot.lock().cancel(Some(header.id)),
            }
        }
    }
}

/// The native inference thread owns this half of the worker channel.
pub struct Decoder {
    receive: mpsc::Receiver<DecodeJob>,
    slot: Arc<Mutex<DecodeSlot>>,
}

impl Decoder {
    /// Block for a decode, returning None once the parent has disconnected.
    pub fn next_reply(&self, engine: &dyn SpeechEngine) -> Option<Reply> {
        let mut job = self.receive.recv().ok()?;
        let result = if job.cancelled.load(Ordering::Acquire) {
            Err(SttError::Cancelled)
        } else {
            engine.transcribe_with_intent(&job.samples, &job.cancelled, job.intent)
        };
        // Return only silence to the idle slot. Publish it before replying so
        // the next request can start immediately, including after cancellation.
        job.samples.fill(0.0);
        *self.slot.lock() = DecodeSlot::Idle(job.samples);
        Some(Reply::inference(
            job.id,
            result,
            job.cancelled.load(Ordering::Acquire),
        ))
    }
}

pub struct Reply {
    pub kind: Kind,
    pub id: u64,
    pub payload: Vec<u8>,
}

impl Reply {
    /// Native error messages can contain private file paths. Only an error tag
    /// crosses the process boundary, never the underlying message.
    fn inference(id: u64, result: Result<SpeechHypothesis, SttError>, cancelled: bool) -> Self {
        let (kind, payload) = match result {
            _ if cancelled => (Kind::Cancelled, Vec::new()),
            Err(SttError::Cancelled) => (Kind::Cancelled, Vec::new()),
            Err(_) => (Kind::Failed, Vec::new()),
            Ok(hypothesis) => match serde_json::to_vec(&hypothesis) {
                Ok(payload) if payload.len() <= MAX_RESPONSE_BYTES => (Kind::Transcript, payload),
                _ => (Kind::Failed, Vec::new()),
            },
        };
        Self { kind, id, payload }
    }

    /// A framing failure retires the worker. A valid reply reporting a failed
    /// inference leaves the transport usable.
    pub fn into_result(self, expected_id: u64) -> io::Result<Result<SpeechHypothesis, SttError>> {
        if self.id != expected_id {
            return Err(invalid_protocol());
        }
        Ok(match self.kind {
            Kind::Transcript => {
                Ok(serde_json::from_slice(&self.payload).map_err(|_| invalid_protocol())?)
            }
            Kind::Cancelled if self.payload.is_empty() => Err(SttError::Cancelled),
            Kind::Failed if self.payload.is_empty() => Err(SttError::InferenceFailed(
                "local speech worker inference failed".into(),
            )),
            _ => return Err(invalid_protocol()),
        })
    }
}

pub fn invalid_protocol() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid local speech worker message",
    )
}

/// A deadline imposed by the supervisor, distinct from an OS transport timeout.
#[derive(Debug, thiserror::Error)]
#[error("local speech worker deadline elapsed")]
pub struct WorkerDeadlineElapsed;

pub fn is_worker_deadline(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<WorkerDeadlineElapsed>())
}

pub fn is_disconnected(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

/// Only a confirmed shutdown permits retry after a decode deadline.
pub fn decode_transport_error(
    error: &io::Error,
    cancelled_or_stopping: bool,
    worker_reaped: bool,
) -> SttError {
    if cancelled_or_stopping {
        SttError::Cancelled
    } else if is_disconnected(error) {
        SttError::WorkerDisconnected
    } else if worker_reaped && is_worker_deadline(error) {
        SttError::WorkerTimedOut
    } else {
        SttError::InferenceFailed(error.to_string())
    }
}

#[cfg(test)]
mod tests;
