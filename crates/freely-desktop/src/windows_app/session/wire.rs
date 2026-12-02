use serde::{de::DeserializeOwned, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER: [u8; 4] = *b"FWS\x01";
const VISUAL_HEADER: [u8; 4] = *b"FVI\x01";

fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Freely session frame")
}

/// Use only after authenticating the pipe peer. Keep a pending read alive
/// across other events, or close the connection if the read is cancelled.
pub(super) async fn read_frame<T: DeserializeOwned>(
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
pub(super) async fn write_frame<T: Serialize>(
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

fn visual_length(length: usize, max_bytes: usize) -> io::Result<u32> {
    if length == 0 || length > max_bytes {
        return Err(invalid_frame());
    }
    u32::try_from(length).map_err(|_| invalid_frame())
}

/// Read the image immediately after its authenticated metadata. An error or
/// cancellation leaves the stream unusable for further frames.
pub(super) async fn read_visual_image(
    stream: &mut (impl AsyncRead + Unpin),
    expected_len: usize,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let expected = visual_length(expected_len, max_bytes)?;
    let mut header = [0; VISUAL_HEADER.len()];
    stream.read_exact(&mut header).await?;
    if header != VISUAL_HEADER || stream.read_u32_le().await? != expected {
        return Err(invalid_frame());
    }
    let mut image = Vec::new();
    image
        .try_reserve_exact(expected_len)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    image.resize(expected_len, 0);
    stream.read_exact(&mut image).await?;
    Ok(image)
}

/// Write the image immediately after its authenticated metadata. An error or
/// cancellation leaves the stream unusable for further frames.
pub(super) async fn write_visual_image(
    stream: &mut (impl AsyncWrite + Unpin),
    png: &[u8],
    max_bytes: usize,
) -> io::Result<()> {
    let length = visual_length(png.len(), max_bytes)?;
    stream.write_all(&VISUAL_HEADER).await?;
    stream.write_u32_le(length).await?;
    stream.write_all(png).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Fixture {
        Start { revision: [u8; 32] },
        Sample(String),
        End,
    }

    #[tokio::test]
    async fn reads_consecutive_messages_and_clean_eof() {
        let (mut writer, mut reader) = tokio::io::duplex(16);
        let outgoing = [
            Fixture::Start { revision: [7; 32] },
            Fixture::Sample("пример\nwith newlines".into()),
            Fixture::End,
        ];
        let ((), received) = tokio::join!(
            async {
                for value in &outgoing {
                    write_frame(&mut writer, value, 1024).await.unwrap();
                }
                drop(writer);
            },
            async {
                for expected in &outgoing {
                    let actual = read_frame::<Fixture>(&mut reader, 1024).await.unwrap();
                    assert_eq!(actual.as_ref(), Some(expected));
                }
                read_frame::<Fixture>(&mut reader, 1024).await.unwrap()
            },
        );
        assert_eq!(received, None);
    }

    #[tokio::test]
    async fn reads_visual_bytes_between_json_frames() {
        let (mut writer, mut reader) = tokio::io::duplex(16);
        let image = b"\x89PNG\r\n\x1a\nfixture\0";
        let ((), ()) = tokio::join!(
            async {
                write_frame(&mut writer, &Fixture::Start { revision: [7; 32] }, 128)
                    .await
                    .unwrap();
                write_visual_image(&mut writer, image, 32).await.unwrap();
                write_frame(&mut writer, &Fixture::End, 128).await.unwrap();
            },
            async {
                assert_eq!(
                    read_frame::<Fixture>(&mut reader, 128).await.unwrap(),
                    Some(Fixture::Start { revision: [7; 32] }),
                );
                assert_eq!(
                    read_visual_image(&mut reader, image.len(), 32)
                        .await
                        .unwrap()
                        .as_slice(),
                    image.as_slice(),
                );
                assert_eq!(
                    read_frame::<Fixture>(&mut reader, 128).await.unwrap(),
                    Some(Fixture::End),
                );
            },
        );
    }

    #[tokio::test]
    async fn rejects_bad_visual_lengths_or_type_before_reading_any_body() {
        for (header, expected, remainder) in [
            (b"FVI\x01\0\0\0\0".as_slice(), 2, b"".as_slice()),
            (b"FVI\x01\x81\0\0\0", 2, b""),
            (b"FVI\x01\x03\0\0\0body", 2, b"body"),
            (b"FWS\x01\x02\0\0\0", 2, b"\x02\0\0\0"),
            (b"FVI\x01\x02\0\0\0", 0, b"FVI\x01\x02\0\0\0"),
            (b"FVI\x01\x02\0\0\0", 129, b"FVI\x01\x02\0\0\0"),
        ] {
            let mut bytes = header;
            let error = read_visual_image(&mut bytes, expected, 128)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(bytes, remainder);
        }
    }

    #[tokio::test]
    async fn truncated_visual_payload_is_an_error_and_invalid_writes_emit_no_header() {
        let mut bytes = b"FVI\x01\x02\0\0\0x".as_slice();
        let error = read_visual_image(&mut bytes, 2, 2).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);

        let mut writer = Vec::new();
        for image in [b"".as_slice(), b"abc"] {
            let error = write_visual_image(&mut writer, image, 2).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(writer.is_empty());
        }
    }

    #[tokio::test]
    async fn rejects_unknown_version_and_oversize_or_empty_payload_before_body() {
        for mut bytes in [
            b"FWS\x02".as_slice(),
            b"FWS\x01\x81\0\0\0",
            b"FWS\x01\0\0\0\0",
        ] {
            let error = read_frame::<Fixture>(&mut bytes, 128).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[tokio::test]
    async fn truncated_data_is_not_a_clean_eof() {
        for mut bytes in [b"F".as_slice(), b"FWS\x01\x05\0", b"FWS\x01\x05\0\0\0\"end"] {
            let error = read_frame::<Fixture>(&mut bytes, 128).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        }
    }

    #[tokio::test]
    async fn rejects_bad_values_without_quoting_the_payload() {
        let mut bytes = b"FWS\x01\x05\0\0\0\"raw\"".as_slice();
        let error = read_frame::<Fixture>(&mut bytes, 128).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "invalid Freely session frame");
    }

    #[tokio::test]
    async fn write_limit_applies_to_json_bytes_without_partial_frames() {
        let value = Fixture::Sample("\n".into());
        let size = serde_json::to_vec(&value).unwrap().len();
        let mut output = Vec::new();
        let error = write_frame(&mut output, &value, size - 1)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty());

        write_frame(&mut output, &value, size).await.unwrap();
        let actual = read_frame::<Fixture>(&mut output.as_slice(), size)
            .await
            .unwrap();
        assert_eq!(actual, Some(value));
    }
}
