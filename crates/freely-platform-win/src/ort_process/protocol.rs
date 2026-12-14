//! Windows pipe adapter for the shared speech protocol. The worker must wait
//! for START because the parent needs to bind it to a kill-on-close job first.

use freely_stt::worker_protocol::{
    invalid_protocol, write_pcm, Framing, Kind, Reply, MAX_RESPONSE_BYTES,
};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SttError};
use std::io::{self, Read, Write};
use std::mem::size_of_val;
use std::thread;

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

fn write_header(writer: &mut impl Write, kind: Kind, id: u64, length: usize) -> io::Result<()> {
    writer.write_all(&Framing::ExplicitStart.encode(kind, id, length)?)
}

pub(super) fn write_request(writer: &mut impl Write, request: Request) -> io::Result<()> {
    match request {
        Request::Start => write_header(writer, Kind::Start, 0, 0)?,
        Request::Cancel { id } => write_header(writer, Kind::Cancel, id, 0)?,
        Request::Decode {
            id,
            samples,
            intent,
        } => {
            write_header(writer, intent.into(), id, size_of_val(samples.as_slice()))?;
            write_pcm(&samples, |body| writer.write_all(body))?;
        }
    }
    writer.flush()
}

pub(super) fn read_reply(reader: &mut impl Read) -> io::Result<Reply> {
    let header = Framing::ExplicitStart.read_header(reader, MAX_RESPONSE_BYTES)?;
    let mut payload = vec![0; header.length];
    reader.read_exact(&mut payload)?;
    Ok(Reply {
        kind: header.kind,
        id: header.id,
        payload,
    })
}

fn write_reply(writer: &mut impl Write, kind: Kind, id: u64, payload: &[u8]) -> io::Result<()> {
    write_header(writer, kind, id, payload.len())?;
    writer.write_all(payload)?;
    writer.flush()
}

pub(super) fn serve(
    mut reader: impl Read + Send + 'static,
    mut writer: impl Write,
    engine: &dyn SpeechEngine,
    max_samples: usize,
) -> Result<(), SttError> {
    // The parent sends START only after assigning this process to its kill-on-close job.
    let start = Framing::ExplicitStart.read_header(&mut reader, 0)?;
    if start.kind != Kind::Start || start.id != 0 {
        return Err(invalid_protocol().into());
    }

    let loaded = engine.ensure_loaded();
    write_reply(
        &mut writer,
        if loaded.is_ok() {
            Kind::Ready
        } else {
            Kind::Failed
        },
        0,
        &[],
    )?;
    loaded?;

    let (requests, decoder) = Framing::ExplicitStart.request_channel(max_samples);
    let control = thread::Builder::new()
        .name("freely-speech-control".into())
        .spawn(move || requests.read_from(reader))?;
    while let Some(reply) = decoder.next_reply(engine) {
        write_reply(&mut writer, reply.kind, reply.id, &reply.payload)?;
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
    use std::mem::size_of;

    #[test]
    fn pipe_requires_start_and_uses_the_original_partial_decode_bytes() {
        let mut bytes = Vec::new();
        write_request(&mut bytes, Request::Start).unwrap();
        assert_eq!(bytes, [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.clear();
        write_request(
            &mut bytes,
            Request::Decode {
                id: 0x0102_0304_0506_0708,
                samples: vec![1.0, -0.5],
                intent: SpeechDecodeIntent::Partial,
            },
        )
        .unwrap();
        assert_eq!(
            bytes,
            [8, 8, 7, 6, 5, 4, 3, 2, 1, 8, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 191,]
        );
    }

    #[test]
    fn ort_rejects_a_pcm_length_beyond_its_window_before_reading_the_body() {
        let mut bytes = Vec::new();
        let ort_pcm_bytes = MAX_MODEL_SAMPLES * size_of::<f32>();
        write_header(
            &mut bytes,
            Kind::Decode,
            1,
            ort_pcm_bytes + size_of::<f32>(),
        )
        .unwrap();
        let (requests, _decoder) = Framing::ExplicitStart.request_channel(MAX_MODEL_SAMPLES);
        let error = requests.read_from(bytes.as_slice()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn partial_decode_rejects_empty_oversized_and_unaligned_pcm() {
        let ort_pcm_bytes = MAX_MODEL_SAMPLES * size_of::<f32>();
        for length in [0, ort_pcm_bytes + size_of::<f32>(), size_of::<f32>() - 1] {
            let mut bytes = Vec::new();
            write_header(&mut bytes, Kind::DecodePartial, 1, length).unwrap();
            let (requests, _decoder) = Framing::ExplicitStart.request_channel(MAX_MODEL_SAMPLES);
            let error = requests.read_from(bytes.as_slice()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn reply_rejects_an_oversized_length_before_reading_the_body() {
        let mut bytes = Vec::new();
        write_header(&mut bytes, Kind::Transcript, 1, MAX_RESPONSE_BYTES + 1).unwrap();
        assert!(matches!(
            read_reply(&mut bytes.as_slice()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        ));
    }
}
