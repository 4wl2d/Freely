use serde::{de::DeserializeOwned, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER: [u8; 4] = *b"FWS\x01";

fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Freely session frame")
}

/// Use only after authenticating the pipe peer. Keep a pending read alive
/// across other events, or close the connection if the read is cancelled.
pub async fn read_frame<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
    max_payload_bytes: usize,
) -> io::Result<Option<T>> {
    let mut header = [0; HEADER.len()];
    if stream.read(&mut header[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut header[1..]).await?;
    if header != HEADER {
        return Err(invalid_frame());
    }
    let length = stream.read_u32_le().await? as usize;
    if length == 0 || length > max_payload_bytes {
        return Err(invalid_frame());
    }
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    payload.resize(length, 0);
    stream.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload)
        .map(Some)
        .map_err(|_| invalid_frame())
}

/// Reject an oversized message before writing its header. A cancelled write
/// may leave a partial frame, so close the connection if it is cancelled.
pub async fn write_frame<T: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    value: &T,
    max_payload_bytes: usize,
) -> io::Result<()> {
    let mut payload = Payload {
        bytes: Vec::new(),
        limit: max_payload_bytes.min(u32::MAX as usize),
    };
    // Serializer errors can quote text from the meeting. Keep them internal.
    serde_json::to_writer(&mut payload, value).map_err(|_| invalid_frame())?;
    stream.write_all(&HEADER).await?;
    stream.write_u32_le(payload.bytes.len() as u32).await?;
    stream.write_all(&payload.bytes).await?;
    stream.flush().await
}

struct Payload {
    bytes: Vec<u8>,
    limit: usize,
}

impl io::Write for Payload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(invalid_frame());
        }
        let length = self.bytes.len() + bytes.len();
        let capacity = self.bytes.capacity();
        if length > capacity {
            let wanted = capacity.saturating_mul(2).max(length).min(self.limit);
            self.bytes
                .try_reserve_exact(wanted - self.bytes.len())
                .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
