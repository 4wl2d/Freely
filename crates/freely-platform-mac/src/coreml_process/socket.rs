//! Parent-side worker socket and bounded I/O. The child uses the same frame
//! primitives, but polls for disconnects on its own control thread.

use super::{DecodeIpcError, WorkerBackend, WorkerExecutable, WorkerLimits};
use freely_stt::worker_protocol::{
    invalid_protocol, write_pcm, Framing, Header, Kind, Reply, WorkerDeadlineElapsed, HEADER_BYTES,
    MAX_RESPONSE_BYTES,
};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use std::io::{self, Read, Write};
use std::mem::size_of_val;
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(4);
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_millis(250);
// A full PCM request crosses the socket in many chunks. Give it up to
// half the two-second capture queue, charged against the decode deadline.
const PCM_TRANSFER_TIMEOUT: Duration = Duration::from_secs(1);
const CANCEL_GRACE: Duration = Duration::from_millis(32);

pub(super) fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            WorkerDeadlineElapsed,
        ));
    }
    Ok(())
}

fn interrupted() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "local speech worker interrupted",
    )
}

fn retryable_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn read_checked(
    stream: &mut UnixStream,
    mut buffer: &mut [u8],
    check: &mut impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<()> {
    while !buffer.is_empty() {
        check(stream)?;
        match stream.read(buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error) if retryable_io(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn receive_header(
    stream: &mut UnixStream,
    max_payload: usize,
    check: &mut impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<Header> {
    let mut header = [0; HEADER_BYTES];
    read_checked(stream, &mut header, check)?;

    Framing::ImmediateStart.decode(header, max_payload)
}

pub(super) fn receive_frame(
    stream: &mut UnixStream,
    max_payload: usize,
    mut check: impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<Reply> {
    let header = receive_header(stream, max_payload, &mut check)?;
    let mut payload = vec![0; header.length];
    read_checked(stream, &mut payload, &mut check)?;
    Ok(Reply {
        kind: header.kind,
        id: header.id,
        payload,
    })
}

fn write_checked(
    stream: &mut UnixStream,
    mut buffer: &[u8],
    deadline: Instant,
    aborted: &impl Fn() -> bool,
) -> io::Result<()> {
    while !buffer.is_empty() {
        if aborted() {
            return Err(interrupted());
        }
        check_deadline(deadline)?;
        match stream.write(buffer) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => buffer = &buffer[count..],
            Err(error) if retryable_io(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn send_frame(
    stream: &mut UnixStream,
    kind: Kind,
    id: u64,
    payload: &[u8],
    deadline: Instant,
    aborted: impl Fn() -> bool,
) -> io::Result<()> {
    let header = Framing::ImmediateStart.encode(kind, id, payload.len())?;
    write_checked(stream, &header, deadline, &aborted)?;
    write_checked(stream, payload, deadline, &aborted)
}

pub(super) fn send_pcm(
    stream: &mut UnixStream,
    id: u64,
    samples: &[f32],
    intent: SpeechDecodeIntent,
    deadline: Instant,
    aborted: &impl Fn() -> bool,
) -> io::Result<()> {
    let header = Framing::ImmediateStart.encode(intent.into(), id, size_of_val(samples))?;
    write_checked(stream, &header, deadline, aborted)?;

    write_pcm(samples, |body| {
        write_checked(stream, body, deadline, aborted)
    })
}

pub(super) fn worker_socket_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (parent, child) = UnixStream::pair()?;
    parent.set_read_timeout(Some(POLL_INTERVAL))?;
    parent.set_write_timeout(Some(POLL_INTERVAL))?;

    // A default 8 KiB local socket can block halfway through one 16 KiB
    // PCM chunk. Buffer a short burst in the request direction only. A full
    // model window still needs an active reader and the same write deadline.
    let request_bytes: libc::c_int = 256 * 1024;
    for (socket, option) in [(&parent, libc::SO_SNDBUF), (&child, libc::SO_RCVBUF)] {
        // SAFETY: both owned sockets are live. Both options read a single int
        // synchronously. If the kernel declines this hint, keep its default.
        let _ = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                std::ptr::from_ref(&request_bytes).cast(),
                size_of_val(&request_bytes) as libc::socklen_t,
            )
        };
    }
    Ok((parent, child))
}

pub(super) struct WorkerProcess {
    pub(super) child: Child,
    pub(super) stream: UnixStream,
    next_id: u64,
    pub(super) limits: &'static WorkerLimits,
}

impl WorkerProcess {
    pub(super) fn spawn(
        executable: &WorkerExecutable,
        model_dir: &Path,
        backend: &WorkerBackend,
    ) -> io::Result<Self> {
        let executable = executable.resolve()?;
        let (parent, child) = worker_socket_pair()?;
        let mut command = Command::new(executable);
        command.env_clear();
        backend.configure(&mut command, model_dir);
        let child = command
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            stream: parent,
            next_id: 1,
            limits: backend.limits(),
        })
    }

    pub(super) fn wait_until_ready(&mut self, aborted: impl Fn() -> bool) -> io::Result<()> {
        let deadline = Instant::now() + self.limits.load_timeout;
        let ready = receive_frame(&mut self.stream, 0, |_| {
            if aborted() {
                return Err(interrupted());
            }
            check_deadline(deadline)
        })?;
        // A stop can arrive while the final ready bytes are being read.
        if aborted() {
            return Err(interrupted());
        }
        if ready.kind == Kind::Ready && ready.id == 0 {
            return Ok(());
        }
        if ready.kind == Kind::Failed && ready.id == 0 {
            return Err(io::Error::other("local speech worker could not load model"));
        }
        Err(invalid_protocol())
    }

    pub(super) fn decode(
        &mut self,
        samples: &[f32],
        intent: SpeechDecodeIntent,
        cancelled: impl Fn() -> bool,
    ) -> Result<Result<SpeechHypothesis, SttError>, DecodeIpcError> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| DecodeIpcError::WriteRequest(invalid_protocol()))?;
        let started = Instant::now();
        send_pcm(
            &mut self.stream,
            id,
            samples,
            intent,
            started + PCM_TRANSFER_TIMEOUT,
            &cancelled,
        )
        .map_err(DecodeIpcError::WriteRequest)?;

        let decode_deadline = started + self.limits.decode_timeout;
        let mut cancel_deadline = None;
        let reply = receive_frame(&mut self.stream, MAX_RESPONSE_BYTES, |stream| {
            if cancelled() && cancel_deadline.is_none() {
                let deadline = Instant::now() + CANCEL_GRACE;
                send_frame(stream, Kind::Cancel, id, &[], deadline, || false)?;
                cancel_deadline = Some(deadline);
            }
            check_deadline(
                cancel_deadline
                    .unwrap_or(decode_deadline)
                    .min(decode_deadline),
            )
        })
        .map_err(DecodeIpcError::ReadResponse)?;

        let result = reply
            .into_result(id)
            .map_err(DecodeIpcError::ReadResponse)?;
        Ok(if cancelled() {
            Err(SttError::Cancelled)
        } else {
            result
        })
    }

    pub(super) fn stop(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let _ = self.stream.shutdown(Shutdown::Both);
        let _ = self.child.kill();
        // A new decoder may only recover from a deadline after the old child is reaped.
        self.child.wait().is_ok()
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.stop();
    }
}
