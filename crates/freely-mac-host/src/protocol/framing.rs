//! Newline-delimited JSON. The frame limit includes the terminating newline.

use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, BufRead, Write};

const MAX_MESSAGE_BYTES: usize = 512 * 1024;

pub fn read_message<T: DeserializeOwned>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let mut bounded = io::Read::take(&mut *reader, (MAX_MESSAGE_BYTES + 1) as u64);
    let bytes = bounded.read_until(b'\n', &mut line)?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes > MAX_MESSAGE_BYTES || line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid IPC message"))
}

pub fn write_message(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() >= MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC frame too large",
        ));
    }
    frame.push(b'\n');
    writer.write_all(&frame)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_limit_includes_newline_and_preserves_the_next_message() {
        // Two JSON quotes and one newline are part of the frame.
        let exact = "x".repeat(MAX_MESSAGE_BYTES - 3);
        let mut wire = Vec::new();
        write_message(&mut wire, &exact).unwrap();
        assert_eq!(wire.len(), MAX_MESSAGE_BYTES);
        let too_large = format!("{exact}x");
        assert!(write_message(&mut wire, &too_large).is_err());
        assert_eq!(wire.len(), MAX_MESSAGE_BYTES);
        write_message(&mut wire, &true).unwrap();
        let mut input = wire.as_slice();
        assert_eq!(read_message::<String>(&mut input).unwrap(), Some(exact));
        assert_eq!(read_message::<bool>(&mut input).unwrap(), Some(true));
        assert_eq!(read_message::<bool>(&mut input).unwrap(), None);
    }

    #[test]
    fn truncated_or_oversize_frames_fail_without_reading_past_the_limit() {
        let mut truncated = &b"true"[..];
        let error = read_message::<bool>(&mut truncated).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let oversized = vec![b'x'; MAX_MESSAGE_BYTES + 10];
        let mut input = oversized.as_slice();
        let error = read_message::<String>(&mut input).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(input.len(), 9);
    }
}
