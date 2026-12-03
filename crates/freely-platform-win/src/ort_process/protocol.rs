use freely_stt::{SpeechDecodeIntent, SpeechEngine, SttError};
use parking_lot::Mutex;
use std::io::{self, Read, Write};
use std::mem::{size_of, size_of_val};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

const START: u8 = 1;
pub(super) const READY: u8 = 2;
const DECODE: u8 = 3;
const CANCEL: u8 = 4;
pub(super) const TRANSCRIPT: u8 = 5;
pub(super) const CANCELLED: u8 = 6;
pub(super) const FAILED: u8 = 7;
const DECODE_PARTIAL: u8 = 8;
const HEADER_BYTES: usize = 13;
const PCM_CHUNK_BYTES: usize = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

struct Header {
    kind: u8,
    id: u64,
    length: usize,
}

pub(super) struct Reply {
    pub kind: u8,
    pub id: u64,
    pub payload: Vec<u8>,
}

pub(super) enum Request {
    Start,
    Decode {
        id: u64,
        samples: Vec<f32>,
        intent: SpeechDecodeIntent,
    },
    Cancel {
        id: u64,
    },
}

pub(super) fn invalid_protocol() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid speech worker message")
}

fn read_header(reader: &mut impl Read, limit: usize) -> io::Result<Header> {
    let mut bytes = [0; HEADER_BYTES];
    reader.read_exact(&mut bytes)?;
    let length = u32::from_le_bytes(bytes[9..].try_into().unwrap()) as usize;
    if length > limit {
        return Err(invalid_protocol());
    }
    Ok(Header {
        kind: bytes[0],
        id: u64::from_le_bytes(bytes[1..9].try_into().unwrap()),
        length,
    })
}

fn write_header(writer: &mut impl Write, kind: u8, id: u64, length: usize) -> io::Result<()> {
    let length = u32::try_from(length).map_err(|_| invalid_protocol())?;
    let mut bytes = [0; HEADER_BYTES];
    bytes[0] = kind;
    bytes[1..9].copy_from_slice(&id.to_le_bytes());
    bytes[9..].copy_from_slice(&length.to_le_bytes());
    writer.write_all(&bytes)
}

pub(super) fn write_request(writer: &mut impl Write, request: Request) -> io::Result<()> {
    match request {
        Request::Start => write_header(writer, START, 0, 0)?,
        Request::Cancel { id } => write_header(writer, CANCEL, id, 0)?,
        Request::Decode {
            id,
            samples,
            intent,
        } => {
            let kind = match intent {
                SpeechDecodeIntent::Final => DECODE,
                SpeechDecodeIntent::Partial => DECODE_PARTIAL,
            };
            write_header(writer, kind, id, size_of_val(samples.as_slice()))?;
            let mut bytes = [0; PCM_CHUNK_BYTES];
            for chunk in samples.chunks(PCM_CHUNK_BYTES / size_of::<f32>()) {
                let body = &mut bytes[..size_of_val(chunk)];
                for (encoded, sample) in body.chunks_exact_mut(4).zip(chunk) {
                    encoded.copy_from_slice(&sample.to_le_bytes());
                }
                writer.write_all(body)?;
            }
        }
    }
    writer.flush()
}

pub(super) fn read_reply(reader: &mut impl Read) -> io::Result<Reply> {
    let header = read_header(reader, MAX_RESPONSE_BYTES)?;
    let mut payload = vec![0; header.length];
    reader.read_exact(&mut payload)?;
    Ok(Reply {
        kind: header.kind,
        id: header.id,
        payload,
    })
}

fn write_reply(writer: &mut impl Write, kind: u8, id: u64, payload: &[u8]) -> io::Result<()> {
    write_header(writer, kind, id, payload.len())?;
    writer.write_all(payload)?;
    writer.flush()
}

fn read_pcm(reader: &mut impl Read, length: usize) -> io::Result<Vec<f32>> {
    let mut bytes = [0; PCM_CHUNK_BYTES];
    let mut samples = Vec::with_capacity(length / size_of::<f32>());
    let mut remaining = length;
    while remaining != 0 {
        let count = remaining.min(bytes.len());
        let body = &mut bytes[..count];
        reader.read_exact(body)?;
        samples.extend(
            body.chunks_exact(4)
                .map(|sample| f32::from_le_bytes(sample.try_into().unwrap())),
        );
        remaining -= count;
    }
    Ok(samples)
}

struct DecodeJob {
    id: u64,
    samples: Vec<f32>,
    intent: SpeechDecodeIntent,
    cancelled: Arc<AtomicBool>,
}

type ActiveDecode = Mutex<Option<(u64, Arc<AtomicBool>)>>;

fn read_requests(
    mut reader: impl Read,
    requests: &mpsc::SyncSender<DecodeJob>,
    active: &ActiveDecode,
    max_pcm_bytes: usize,
    accept_partial: bool,
) -> io::Result<()> {
    let mut last_id = 0;
    loop {
        let header = read_header(&mut reader, max_pcm_bytes)?;
        match header.kind {
            DECODE | DECODE_PARTIAL
                if (header.kind == DECODE || accept_partial)
                    && header.id > last_id
                    && header.length != 0
                    && header.length.is_multiple_of(size_of::<f32>()) =>
            {
                if active.lock().is_some() {
                    return Err(invalid_protocol());
                }
                last_id = header.id;
                let intent = if header.kind == DECODE_PARTIAL {
                    SpeechDecodeIntent::Partial
                } else {
                    SpeechDecodeIntent::Final
                };
                let samples = read_pcm(&mut reader, header.length)?;
                let cancelled = Arc::new(AtomicBool::new(false));
                *active.lock() = Some((header.id, Arc::clone(&cancelled)));
                requests
                    .try_send(DecodeJob {
                        id: header.id,
                        samples,
                        intent,
                        cancelled,
                    })
                    .map_err(|_| invalid_protocol())?;
            }
            CANCEL if header.id != 0 && header.id <= last_id && header.length == 0 => {
                if let Some((id, cancelled)) = active.lock().as_ref() {
                    if *id == header.id {
                        cancelled.store(true, Ordering::Release);
                    }
                }
            }
            _ => return Err(invalid_protocol()),
        }
    }
}

pub(super) fn serve(
    mut reader: impl Read + Send + 'static,
    mut writer: impl Write,
    engine: &dyn SpeechEngine,
    max_samples: usize,
    accept_partial: bool,
) -> Result<(), SttError> {
    // The parent sends START only after assigning this process to its kill-on-close job.
    let start = read_header(&mut reader, 0)?;
    if start.kind != START || start.id != 0 {
        return Err(invalid_protocol().into());
    }

    let loaded = engine.ensure_loaded();
    write_reply(
        &mut writer,
        if loaded.is_ok() { READY } else { FAILED },
        0,
        &[],
    )?;
    loaded?;

    let active = Arc::new(ActiveDecode::default());
    let (send, receive) = mpsc::sync_channel(1);
    let receiving = Arc::clone(&active);
    let max_pcm_bytes = max_samples * size_of::<f32>();
    let control = thread::Builder::new()
        .name("freely-speech-control".into())
        .spawn(move || {
            let result = read_requests(reader, &send, &receiving, max_pcm_bytes, accept_partial);
            if let Some((_, cancel)) = receiving.lock().as_ref() {
                cancel.store(true, Ordering::Release);
            }
            result
        })?;

    for job in receive {
        let result = engine.transcribe_with_intent(&job.samples, &job.cancelled, job.intent);
        *active.lock() = None;
        if job.cancelled.load(Ordering::Acquire) || matches!(result, Err(SttError::Cancelled)) {
            write_reply(&mut writer, CANCELLED, job.id, &[])?;
            continue;
        }
        // The pipe carries only a bounded result or an error code. Native errors can include paths.
        let encoded = result
            .ok()
            .and_then(|hypothesis| serde_json::to_vec(&hypothesis).ok());
        match encoded
            .as_deref()
            .filter(|payload| payload.len() <= MAX_RESPONSE_BYTES)
        {
            Some(payload) => write_reply(&mut writer, TRANSCRIPT, job.id, payload)?,
            None => write_reply(&mut writer, FAILED, job.id, &[])?,
        }
    }

    match control
        .join()
        .map_err(|_| io::Error::other("speech worker control thread failed"))?
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_stt::tdt::MAX_MODEL_SAMPLES;

    #[test]
    fn ort_rejects_a_pcm_length_beyond_its_window_before_reading_the_body() {
        let mut bytes = Vec::new();
        let ort_pcm_bytes = MAX_MODEL_SAMPLES * size_of::<f32>();
        write_header(&mut bytes, DECODE, 1, ort_pcm_bytes + size_of::<f32>()).unwrap();
        let (send, _receive) = mpsc::sync_channel(1);
        let active = ActiveDecode::default();
        let error =
            read_requests(bytes.as_slice(), &send, &active, ort_pcm_bytes, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(active.lock().is_none());
    }

    #[test]
    fn partial_decode_rejects_disabled_mode_oversized_and_unaligned_pcm() {
        let ort_pcm_bytes = MAX_MODEL_SAMPLES * size_of::<f32>();
        for (length, accept_partial) in [
            (size_of::<f32>(), false),
            (ort_pcm_bytes + size_of::<f32>(), true),
            (size_of::<f32>() - 1, true),
        ] {
            let mut bytes = Vec::new();
            write_header(&mut bytes, DECODE_PARTIAL, 1, length).unwrap();
            let (send, _receive) = mpsc::sync_channel(1);
            let active = ActiveDecode::default();
            let error = read_requests(
                bytes.as_slice(),
                &send,
                &active,
                ort_pcm_bytes,
                accept_partial,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(active.lock().is_none());
        }
    }

    #[test]
    fn reply_rejects_an_oversized_length_before_reading_the_body() {
        let mut bytes = Vec::new();
        write_header(&mut bytes, TRANSCRIPT, 1, MAX_RESPONSE_BYTES + 1).unwrap();
        assert!(matches!(
            read_reply(&mut bytes.as_slice()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        ));
    }
}
