//! AWS Transcribe WebSocket event-stream frames.
//!
//! Each WebSocket binary message carries one event-stream frame. The upgrade
//! URL is signed separately. The WebSocket audio envelope carries the three
//! AudioEvent headers and raw PCM.

use std::fmt;

pub(super) const MAX_FRAME_BYTES: usize = 128 * 1024;
const MAX_HEADER_BYTES: usize = 4 * 1024;
const MAX_HEADERS: usize = 32;
const MAX_AUDIO_BYTES: usize = 32_000; // One second of 16 kHz mono PCM16.
const PRELUDE_BYTES: usize = 8;
const CRC_BYTES: usize = 4;
const HEADERS_OFFSET: usize = PRELUDE_BYTES + CRC_BYTES;
const FRAME_OVERHEAD: usize = HEADERS_OFFSET + CRC_BYTES;
const STRING_TYPE: u8 = 7;

const AUDIO_HEADERS: [(&str, &str); 3] = [
    (":content-type", "application/octet-stream"),
    (":event-type", "AudioEvent"),
    (":message-type", "event"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameError {
    Length,
    PreludeChecksum,
    MessageChecksum,
    Header,
    Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Exception {
    BadRequest,
    Conflict,
    InternalFailure,
    LimitExceeded,
    ServiceUnavailable,
    Unauthorized,
    Other,
}

#[derive(PartialEq, Eq)]
pub(super) enum Event<'a> {
    Transcript(&'a [u8]),
    Exception(Exception),
}

impl fmt::Debug for Event<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Transcript(_) => formatter.write_str("Transcript"),
            Event::Exception(error) => formatter.debug_tuple("Exception").field(error).finish(),
        }
    }
}

/// An empty audio event ends input while the WebSocket remains open for finals.
pub(super) fn encode_audio(pcm: &[u8]) -> Result<Vec<u8>, FrameError> {
    if pcm.len() > MAX_AUDIO_BYTES || !pcm.len().is_multiple_of(2) {
        return Err(FrameError::Length);
    }
    Ok(encode(&AUDIO_HEADERS, pcm))
}

pub(super) fn encode(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let header_bytes: usize = headers
        .iter()
        .map(|(name, value)| 1 + name.len() + 1 + 2 + value.len())
        .sum();
    let total = FRAME_OVERHEAD + header_bytes + payload.len();
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(header_bytes as u32).to_be_bytes());
    frame.extend_from_slice(&crc32fast::hash(&frame).to_be_bytes());
    for (name, value) in headers {
        frame.push(name.len() as u8);
        frame.extend_from_slice(name.as_bytes());
        frame.push(STRING_TYPE);
        frame.extend_from_slice(&(value.len() as u16).to_be_bytes());
        frame.extend_from_slice(value.as_bytes());
    }
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&crc32fast::hash(&frame).to_be_bytes());
    frame
}

pub(super) fn decode(frame: &[u8]) -> Result<Event<'_>, FrameError> {
    if !(FRAME_OVERHEAD..=MAX_FRAME_BYTES).contains(&frame.len()) {
        return Err(FrameError::Length);
    }
    let prelude = &frame[..PRELUDE_BYTES];
    if crc32fast::hash(prelude) != read_u32(&frame[PRELUDE_BYTES..HEADERS_OFFSET]) {
        return Err(FrameError::PreludeChecksum);
    }
    let total = read_u32(&prelude[..4]) as usize;
    let header_bytes = read_u32(&prelude[4..]) as usize;
    if total != frame.len()
        || header_bytes > MAX_HEADER_BYTES
        || header_bytes > total - FRAME_OVERHEAD
    {
        return Err(FrameError::Length);
    }
    let checksum_offset = total - CRC_BYTES;
    if crc32fast::hash(&frame[..checksum_offset]) != read_u32(&frame[checksum_offset..]) {
        return Err(FrameError::MessageChecksum);
    }
    let payload_offset = HEADERS_OFFSET + header_bytes;
    let headers = Headers::parse(&frame[HEADERS_OFFSET..payload_offset])?;
    let payload = &frame[payload_offset..checksum_offset];
    match headers.message_type {
        Some("event")
            if headers.event_type == Some("TranscriptEvent")
                && headers.content_type == Some("application/json")
                && headers.exception_type.is_none()
                && !payload.is_empty() =>
        {
            Ok(Event::Transcript(payload))
        }
        Some("exception")
            if headers.content_type == Some("application/json") && headers.event_type.is_none() =>
        {
            let kind = headers
                .exception_type
                .filter(|value| !value.is_empty())
                .ok_or(FrameError::Event)?;
            Ok(Event::Exception(match kind {
                "BadRequestException" | "ValidationException" => Exception::BadRequest,
                "ConflictException" => Exception::Conflict,
                "InternalFailureException" | "InternalFailure" => Exception::InternalFailure,
                "LimitExceededException" | "ThrottlingException" | "TooManyRequestsException" => {
                    Exception::LimitExceeded
                }
                "ServiceUnavailableException" | "ServiceUnavailable" => {
                    Exception::ServiceUnavailable
                }
                "AccessDeniedException"
                | "UnauthorizedException"
                | "UnrecognizedClientException"
                | "InvalidClientTokenId"
                | "InvalidSignatureException"
                | "SignatureDoesNotMatch"
                | "ExpiredToken"
                | "ExpiredTokenException" => Exception::Unauthorized,
                _ => Exception::Other,
            }))
        }
        _ => Err(FrameError::Event),
    }
}

#[derive(Default)]
struct Headers<'a> {
    message_type: Option<&'a str>,
    event_type: Option<&'a str>,
    exception_type: Option<&'a str>,
    content_type: Option<&'a str>,
}

impl<'a> Headers<'a> {
    fn parse(mut cursor: &'a [u8]) -> Result<Self, FrameError> {
        let mut headers = Self::default();
        let mut names = [""; MAX_HEADERS];
        let mut count = 0;
        while !cursor.is_empty() {
            let length = take(&mut cursor, 1)?[0] as usize;
            if count == MAX_HEADERS || !(1..=127).contains(&length) {
                return Err(FrameError::Header);
            }
            let name =
                std::str::from_utf8(take(&mut cursor, length)?).map_err(|_| FrameError::Header)?;
            if names[..count].contains(&name) {
                return Err(FrameError::Header);
            }
            names[count] = name;
            count += 1;

            let value = read_header_value(&mut cursor)?;
            let stored = match name {
                ":message-type" => &mut headers.message_type,
                ":event-type" => &mut headers.event_type,
                ":exception-type" => &mut headers.exception_type,
                ":content-type" => &mut headers.content_type,
                _ => continue,
            };
            *stored = Some(value.ok_or(FrameError::Header)?);
        }
        Ok(headers)
    }
}

fn read_header_value<'a>(cursor: &mut &'a [u8]) -> Result<Option<&'a str>, FrameError> {
    let kind = take(cursor, 1)?[0];
    let length = match kind {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        4 => 4,
        5 | 8 => 8,
        6 | STRING_TYPE => {
            let number = take(cursor, 2)?;
            u16::from_be_bytes([number[0], number[1]]) as usize
        }
        9 => 16,
        _ => return Err(FrameError::Header),
    };
    let data = take(cursor, length)?;
    if kind == STRING_TYPE {
        return std::str::from_utf8(data)
            .map(Some)
            .map_err(|_| FrameError::Header);
    }
    Ok(None)
}

fn take<'a>(cursor: &mut &'a [u8], length: usize) -> Result<&'a [u8], FrameError> {
    let (data, rest) = cursor.split_at_checked(length).ok_or(FrameError::Header)?;
    *cursor = rest;
    Ok(data)
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSCRIPT: [(&str, &str); 3] = [
        (":message-type", "event"),
        (":content-type", "application/json"),
        (":event-type", "TranscriptEvent"),
    ];

    #[test]
    fn audio_and_end_match_independent_crc_fixtures() {
        let pcm = [0, 128, 255, 127];
        let frame = encode_audio(&pcm).unwrap();
        assert_eq!(
            &frame[..12],
            &[0, 0, 0, 108, 0, 0, 0, 88, 0x5c, 0x50, 0x9c, 0xe3]
        );
        assert_eq!(&frame[100..104], &pcm);
        assert_eq!(&frame[104..], &[0x51, 0x9f, 0x2c, 0xc4]);

        let end = encode_audio(&[]).unwrap();
        assert_eq!(
            &end[..12],
            &[0, 0, 0, 104, 0, 0, 0, 88, 0xa9, 0xd0, 0x3a, 0x23]
        );
        assert_eq!(&end[100..], &[0x5c, 0xc6, 0x40, 0x95]);
        assert_eq!(encode_audio(&[0]), Err(FrameError::Length));
        assert_eq!(
            encode_audio(&vec![0; MAX_AUDIO_BYTES + 2]),
            Err(FrameError::Length)
        );
    }

    #[test]
    fn response_borrows_without_exposing_payload_in_debug() {
        let body = br#"{"Transcript":{"Results":["private speech"]}}"#;
        let frame = encode(&TRANSCRIPT, body);
        let expected = &frame[frame.len() - CRC_BYTES - body.len()..frame.len() - CRC_BYTES];
        let Event::Transcript(text) = decode(&frame).unwrap() else {
            panic!("expected transcript");
        };
        assert_eq!(text, body);
        assert!(std::ptr::eq(text, expected));
        assert_eq!(format!("{:?}", Event::Transcript(text)), "Transcript");
    }

    #[test]
    fn typed_exception_ignores_service_error_body() {
        let exception = [
            (":message-type", "exception"),
            (":exception-type", "UnrecognizedClientException"),
            (":content-type", "application/json"),
        ];
        let frame = encode(&exception, br#"{"Message":"fixture credential detail"}"#);
        assert_eq!(
            decode(&frame),
            Ok(Event::Exception(Exception::Unauthorized))
        );
    }

    #[test]
    fn rejects_corrupt_checksums_trailing_bytes_and_short_frames() {
        let frame = encode(&TRANSCRIPT, b"{}");
        assert_eq!(decode(&frame[..15]), Err(FrameError::Length));

        let mut corrupt = frame.clone();
        corrupt[4] ^= 0x80;
        assert_eq!(decode(&corrupt), Err(FrameError::PreludeChecksum));
        let mut corrupt = frame.clone();
        corrupt[HEADERS_OFFSET] ^= 0x80;
        assert_eq!(decode(&corrupt), Err(FrameError::MessageChecksum));
        let mut concatenated = frame.clone();
        concatenated.extend_from_slice(&frame);
        assert_eq!(decode(&concatenated), Err(FrameError::Length));
    }

    #[test]
    fn rejects_duplicate_headers_and_unknown_header_value_types() {
        let mut headers = TRANSCRIPT.to_vec();
        headers.push((":message-type", "event"));
        assert_eq!(decode(&encode(&headers, b"{}")), Err(FrameError::Header));

        let mut malformed = encode(&TRANSCRIPT, b"{}");
        let kind_offset = HEADERS_OFFSET + 1 + TRANSCRIPT[0].0.len();
        malformed[kind_offset] = 255;
        let checksum_offset = malformed.len() - CRC_BYTES;
        let checksum = crc32fast::hash(&malformed[..checksum_offset]).to_be_bytes();
        malformed[checksum_offset..].copy_from_slice(&checksum);
        assert_eq!(decode(&malformed), Err(FrameError::Header));
    }
}
