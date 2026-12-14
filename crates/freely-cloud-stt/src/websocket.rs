//! Single-hop WebSocket transport for the real-time speech adapters.
//!
//! Adapters own their authenticated request and protocol handshake. This module
//! owns TLS, frame limits, deadlines, consent checks and transport error mapping.
//! Never return a peer response, URL, or serialized request to the UI.

use freely_audio::StreamingSpeechOutput;
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{
    stream::{SplitSink, SplitStream},
    Sink, SinkExt,
};
use std::{
    future::{pending, poll_fn, Future},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    task::Poll,
    time::Duration,
};
use tokio::{net::TcpStream, time};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{http::Request, protocol::WebSocketConfig, Error as WebSocketError, Message},
    Connector, MaybeTlsStream, WebSocketStream,
};

// Tungstenite's Debug/Trace output can include authorization headers, signed
// URLs, audio frames and transcripts.
const _: () = assert!(log::STATIC_MAX_LEVEL as usize <= log::LevelFilter::Info as usize);

pub(super) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub(super) type SocketWriter = SplitSink<Socket, Message>;
pub(super) type SocketReader = SplitStream<Socket>;

pub(super) const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const PING_INTERVAL: Duration = Duration::from_secs(10);

pub(super) fn system_tls() -> Result<Arc<rustls::ClientConfig>, CloudSpeechError> {
    let mut roots = rustls::RootCertStore::empty();
    let (loaded, _) =
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if loaded == 0 {
        return Err(CloudSpeechError::Unavailable);
    }
    // Reqwest and GPUI can enable different Rustls providers in the same binary.
    // Select the workspace's AWS-LC implementation explicitly for this connector.
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| CloudSpeechError::Configuration)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(tls))
}

pub(super) fn classify_socket_error(error: WebSocketError) -> CloudSpeechError {
    match error {
        WebSocketError::Http(response) => crate::http::status_error(response.status().as_u16()),
        WebSocketError::Protocol(_) | WebSocketError::Capacity(_) | WebSocketError::Utf8(_) => {
            CloudSpeechError::Protocol
        }
        WebSocketError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
            CloudSpeechError::TimedOut
        }
        WebSocketError::Tls(_) => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Disconnected,
    }
}

pub(super) async fn close_probe(mut socket: Socket) -> Result<(), CloudSpeechError> {
    time::timeout(WRITE_TIMEOUT, socket.close(None))
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)
}

pub(super) async fn connect(
    request: Request<()>,
    tls: &Arc<rustls::ClientConfig>,
    max_message_bytes: usize,
) -> Result<Socket, CloudSpeechError> {
    let config = WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(256 * 1024)
        .max_frame_size(Some(max_message_bytes))
        .max_message_size(Some(max_message_bytes));
    let connector = Connector::Rustls(Arc::clone(tls));
    // A redirect must never carry credentials to another origin.
    let (socket, _) = time::timeout(
        OPEN_TIMEOUT,
        connect_async_tls_with_config(request, Some(config), false, Some(connector)),
    )
    .await
    .map_err(|_| CloudSpeechError::TimedOut)?
    .map_err(classify_socket_error)?;
    Ok(socket)
}

pub(super) fn ensure_active(output: Option<&StreamingSpeechOutput>) -> Result<(), SttError> {
    if output.is_some_and(StreamingSpeechOutput::is_cancelled) {
        return Err(SttError::Cancelled);
    }
    Ok(())
}

/// Only a setup probe without captured audio may omit the source.
pub(super) async fn write_message(
    socket: &mut (impl Sink<Message, Error = WebSocketError> + Unpin),
    message: Message,
    output: Option<&StreamingSpeechOutput>,
) -> Result<(), SttError> {
    checked_write(socket.send(message), || ensure_active(output)).await
}

pub(super) async fn flush_pong(
    socket: &mut Socket,
    output: Option<&StreamingSpeechOutput>,
) -> Result<(), SttError> {
    checked_write(socket.flush(), || ensure_active(output)).await
}

async fn checked_write(
    write: impl Future<Output = Result<(), WebSocketError>>,
    ensure_active: impl Fn() -> Result<(), SttError>,
) -> Result<(), SttError> {
    tokio::pin!(write);
    let guarded = poll_fn(|cx| {
        // A write waiting for socket capacity may resume after revocation.
        if let Err(error) = ensure_active() {
            return Poll::Ready(Err(error));
        }
        write
            .as_mut()
            .poll(cx)
            .map(|result| result.map_err(|error| classify_socket_error(error).into()))
    });
    time::timeout(WRITE_TIMEOUT, guarded)
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
}

/// The writer and reader are polled together and dropped together. A local
/// boundary allows a short drain of old finals before the next capture starts.
/// A peer close before the writer finishes is an unexpected disconnect.
pub(super) async fn send_and_drain<T>(
    send: impl Future<Output = Result<T, SttError>>,
    receive: impl Future<Output = Result<(), SttError>>,
    drain_timeout: Duration,
) -> Result<T, SttError> {
    tokio::pin!(receive);
    tokio::select! {
        biased;
        result = send => {
            let end = result?;
            if let Ok(drained) = time::timeout(drain_timeout, receive).await {
                drained?;
            }
            Ok(end)
        }
        result = &mut receive => {
            result?;
            Err(CloudSpeechError::Disconnected.into())
        }
    }
}

/// Track the PCM time represented by binary frames independently of any
/// additional protocol framing. Shared by the split writer and reader.
#[derive(Default)]
pub(super) struct BinaryStream {
    sent_samples: AtomicU64,
    pub heartbeat: Heartbeat,
}

impl BinaryStream {
    pub(super) fn sent_seconds(&self) -> f64 {
        self.sent_samples.load(Ordering::Acquire) as f64 / f64::from(crate::pcm::SAMPLE_RATE)
    }

    pub(super) async fn write(
        &self,
        writer: &mut SocketWriter,
        samples: usize,
        frame: Vec<u8>,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        // A response can arrive while the sink finishes flushing this frame.
        self.sent_samples
            .fetch_add(samples as u64, Ordering::Release);
        write_message(writer, Message::Binary(frame.into()), Some(output)).await
    }
}

/// One ping per interval. Only the matching pong extends the connection.
/// Split readers and writers share this state without a spawned timer task.
#[derive(Default)]
pub(super) struct Heartbeat {
    sent: AtomicU64,
    acknowledged: AtomicU64,
}

impl Heartbeat {
    pub(super) fn interval() -> time::Interval {
        let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        ping
    }

    pub(super) fn ping(&self) -> Result<Message, CloudSpeechError> {
        let prior = self.sent.load(Ordering::Relaxed);
        if self.acknowledged.load(Ordering::Acquire) != prior {
            return Err(CloudSpeechError::TimedOut);
        }
        let next = prior.wrapping_add(1);
        self.sent.store(next, Ordering::Release);
        Ok(Message::Ping(next.to_le_bytes().to_vec().into()))
    }

    pub(super) fn pong(&self, payload: &[u8]) {
        let pending = self.sent.load(Ordering::Acquire);
        if payload == pending.to_le_bytes() {
            self.acknowledged.store(pending, Ordering::Release);
        }
    }
}

pub(super) async fn wait_deadline(deadline: Option<time::Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => pending::<()>().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        task::{Context, Waker},
    };

    #[tokio::test]
    async fn a_split_socket_distinguishes_a_local_drain_from_an_early_peer_close() {
        let drain = Duration::from_secs(1);
        let clean = send_and_drain(async { Ok("boundary") }, async { Ok(()) }, drain).await;
        assert_eq!(clean.unwrap(), "boundary");
        let early =
            send_and_drain(pending::<Result<(), SttError>>(), async { Ok(()) }, drain).await;
        assert!(matches!(
            early,
            Err(SttError::CloudSpeech(CloudSpeechError::Disconnected))
        ));
        let malformed = send_and_drain(
            async { Ok(()) },
            async { Err(CloudSpeechError::Protocol.into()) },
            drain,
        )
        .await;
        assert!(matches!(
            malformed,
            Err(SttError::CloudSpeech(CloudSpeechError::Protocol))
        ));
    }

    #[test]
    fn a_delayed_or_unrelated_pong_does_not_keep_a_stalled_connection_open() {
        let heart = Heartbeat::default();
        let Message::Ping(first) = heart.ping().unwrap() else {
            panic!("expected a ping");
        };
        heart.pong(b"unrelated");
        assert_eq!(heart.ping(), Err(CloudSpeechError::TimedOut));
        heart.pong(&first);
        assert!(heart.ping().is_ok());
        heart.pong(&first);
        assert_eq!(heart.ping(), Err(CloudSpeechError::TimedOut));
    }

    #[tokio::test]
    async fn revocation_prevents_resuming_a_pending_socket_write() {
        let active = Cell::new(true);
        let polled = Cell::new(0);
        let write = poll_fn(|_| {
            polled.set(polled.get() + 1);
            Poll::Pending
        });
        let send = checked_write(write, || {
            active.get().then_some(()).ok_or(SttError::Cancelled)
        });
        tokio::pin!(send);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(send.as_mut().poll(&mut cx).is_pending());
        active.set(false);
        assert!(matches!(send.await, Err(SttError::Cancelled)));
        assert_eq!(polled.get(), 1);
    }
}
