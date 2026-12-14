//! Synchronous Windows pipes require dedicated reader and writer threads.
//! A bounded channel permits one request and its cancellation in flight.

use super::protocol::{read_reply, write_request, Request};
use freely_stt::worker_protocol::{invalid_protocol, Kind, Reply, WorkerDeadlineElapsed};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CANCEL_GRACE: Duration = Duration::from_millis(200);
const POLL_INTERVAL: Duration = Duration::from_millis(8);
const PIPE_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct PipeBridge {
    requests: Option<SyncSender<Request>>,
    replies: Receiver<io::Result<Reply>>,
    threads: [JoinHandle<()>; 2],
}

impl PipeBridge {
    pub(super) fn start(
        mut output: impl Read + Send + 'static,
        mut input: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        // One decode can be queued with its cancellation before the writer wakes.
        let (request, writer) = mpsc::sync_channel(2);
        let (reader, replies) = mpsc::sync_channel(1);
        let failures = reader.clone();
        let write = thread::Builder::new()
            .name("freely-speech-pipe-out".into())
            .spawn(move || {
                for message in writer {
                    if let Err(error) = write_request(&mut input, message) {
                        let _ = failures.try_send(Err(error));
                        break;
                    }
                }
            })?;
        let read = thread::Builder::new()
            .name("freely-speech-pipe-in".into())
            .spawn(move || loop {
                let reply = read_reply(&mut output);
                let failed = reply.is_err();
                if reader.try_send(reply).is_err() || failed {
                    break;
                }
            })?;
        Ok(Self {
            requests: Some(request),
            replies,
            threads: [write, read],
        })
    }

    fn send(&self, message: Request) -> io::Result<()> {
        self.requests
            .as_ref()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .try_send(message)
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    fn receive(&self, mut deadline: impl FnMut() -> io::Result<Instant>) -> io::Result<Reply> {
        loop {
            let remaining = deadline()?.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    WorkerDeadlineElapsed,
                ));
            }
            match self.replies.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }

    pub(super) fn disconnect(&mut self) {
        self.requests.take();
    }

    pub(super) fn join(self) -> bool {
        drop(self.requests);
        let deadline = Instant::now() + PIPE_JOIN_TIMEOUT;
        let mut joined = true;
        for thread in self.threads {
            while !thread.is_finished() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::park_timeout(remaining.min(POLL_INTERVAL));
            }
            joined &= thread.is_finished() && thread.join().is_ok();
        }
        joined
    }
}

pub(super) fn wait_ready(
    bridge: &PipeBridge,
    timeout: Duration,
    aborted: impl Fn() -> bool,
) -> io::Result<()> {
    if aborted() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    bridge.send(Request::Start)?;
    let deadline = Instant::now() + timeout;
    let response = bridge.receive(|| {
        if aborted() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(deadline)
    })?;
    if response.id != 0 || !response.payload.is_empty() {
        return Err(invalid_protocol());
    }
    match response.kind {
        Kind::Ready => Ok(()),
        Kind::Failed => Err(io::Error::other(
            "speech worker could not load the verified local model",
        )),
        _ => Err(invalid_protocol()),
    }
}

pub(super) fn decode(
    bridge: &PipeBridge,
    id: u64,
    samples: &[f32],
    intent: SpeechDecodeIntent,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    stopping: impl Fn() -> bool,
) -> io::Result<Result<SpeechHypothesis, SttError>> {
    if cancelled() || stopping() {
        return Ok(Err(SttError::Cancelled));
    }
    bridge.send(Request::Decode {
        id,
        samples: samples.to_vec(),
        intent,
    })?;
    let decode_deadline = Instant::now() + timeout;
    let mut cancel_deadline = None;
    let response = bridge.receive(|| {
        if stopping() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if cancelled() && cancel_deadline.is_none() {
            bridge.send(Request::Cancel { id })?;
            cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
        }
        Ok(cancel_deadline
            .unwrap_or(decode_deadline)
            .min(decode_deadline))
    })?;
    let result = response.into_result(id)?;
    Ok(if cancelled() || stopping() {
        Err(SttError::Cancelled)
    } else {
        result
    })
}
