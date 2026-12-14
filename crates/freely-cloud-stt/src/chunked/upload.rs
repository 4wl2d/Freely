//! A multipart WAV body can outlive its original request future. Check
//! admission again as the HTTP client pulls each bounded piece.

use futures_util::{stream, Stream};
use std::io;

const UPLOAD_CHUNK_BYTES: usize = 16 * 1024;

pub(super) fn wav_chunks(
    audio: Vec<u8>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> impl Stream<Item = io::Result<Vec<u8>>> + Send + 'static {
    let mut offset = 0;
    // Reqwest may poll the multipart body independently of the source task.
    stream::iter(std::iter::from_fn(move || {
        if offset == audio.len() {
            return None;
        }
        let end = (offset + UPLOAD_CHUNK_BYTES).min(audio.len());
        let bytes = (!cancelled()).then(|| audio[offset..end].to_vec());
        if let Some(bytes) = bytes.filter(|_| !cancelled()) {
            offset = end;
            return Some(Ok(bytes));
        }
        offset = audio.len();
        Some(Err(io::ErrorKind::Interrupted.into()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn wav_upload_aborts_before_yielding_the_next_chunk_after_revocation() {
        let stopped = Arc::new(AtomicBool::new(false));
        let gate = Arc::clone(&stopped);
        let upload = wav_chunks(vec![7; UPLOAD_CHUNK_BYTES + 1], move || {
            gate.load(Ordering::Acquire)
        });
        tokio::pin!(upload);
        assert_eq!(
            upload.next().await.unwrap().unwrap(),
            vec![7; UPLOAD_CHUNK_BYTES]
        );

        stopped.store(true, Ordering::Release);
        let error = upload.next().await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(upload.next().await.is_none());
    }

    #[tokio::test]
    async fn an_admitted_wav_upload_yields_exactly_the_declared_bytes() {
        let mut audio = vec![7; UPLOAD_CHUNK_BYTES];
        audio.extend_from_slice(&[8, 9]);
        let chunks = wav_chunks(audio.clone(), || false);
        let received: Vec<_> = chunks.collect().await;
        assert_eq!(
            received
                .into_iter()
                .collect::<io::Result<Vec<_>>>()
                .unwrap()
                .concat(),
            audio
        );
    }
}
