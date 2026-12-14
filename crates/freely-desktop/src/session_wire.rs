//! Bounded framing for authenticated session and Plan pipes.
//!
//! JSON messages use FWS v1. A screen frame follows its metadata as raw FVI
//! bytes so a large image never passes through JSON. Dropping a read or write
//! can leave a partial frame. Keep it alive across events or close the pipe.

use serde::{de::DeserializeOwned, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER: [u8; 4] = *b"FWS\x01";

const VISUAL_HEADER: [u8; 4] = *b"FVI\x01";

fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Freely session frame")
}

fn payload_length(length: usize, max_bytes: usize) -> io::Result<u32> {
    if length == 0 || length > max_bytes {
        return Err(invalid_frame());
    }
    u32::try_from(length).map_err(|_| invalid_frame())
}

async fn read_payload(stream: &mut (impl AsyncRead + Unpin), length: usize) -> io::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    payload.resize(length, 0);
    stream.read_exact(&mut payload).await?;
    Ok(payload)
}

async fn write_payload(
    stream: &mut (impl AsyncWrite + Unpin),
    header: [u8; 4],
    bytes: &[u8],
    max_bytes: usize,
) -> io::Result<()> {
    let length = payload_length(bytes.len(), max_bytes)?;
    stream.write_all(&header).await?;
    stream.write_u32_le(length).await?;
    stream.write_all(bytes).await?;
    stream.flush().await
}

/// Return None only for EOF between complete messages.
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
    payload_length(length, max_payload_bytes)?;
    let payload = read_payload(stream, length).await?;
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
    write_payload(stream, HEADER, &payload.bytes, max_payload_bytes).await
}

/// Read the image immediately after its authenticated metadata. An error or
/// cancellation leaves the stream unusable for further frames.
pub async fn read_visual_image(
    stream: &mut (impl AsyncRead + Unpin),
    expected_len: usize,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let expected = payload_length(expected_len, max_bytes)?;
    let mut header = [0; VISUAL_HEADER.len()];
    stream.read_exact(&mut header).await?;
    if header != VISUAL_HEADER || stream.read_u32_le().await? != expected {
        return Err(invalid_frame());
    }
    read_payload(stream, expected_len).await
}

/// Write the image immediately after its authenticated metadata. An error or
/// cancellation leaves the stream unusable for further frames.
pub async fn write_visual_image(
    stream: &mut (impl AsyncWrite + Unpin),
    png: &[u8],
    max_bytes: usize,
) -> io::Result<()> {
    write_payload(stream, VISUAL_HEADER, png, max_bytes).await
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

#[cfg(test)]
mod tests;
