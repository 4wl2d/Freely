//! Decode a complete mono f32le clip. Callers verify any required length and digest.
use anyhow::{ensure, Result};

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<f32>> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    ensure!(
        !chunks.is_empty() && tail.is_empty(),
        "expected whole f32 PCM samples"
    );
    let samples: Vec<_> = chunks.iter().copied().map(f32::from_le_bytes).collect();
    ensure!(
        samples.iter().all(|sample| sample.is_finite()),
        "non-finite PCM input"
    );
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_complete_finite_little_endian_pcm() {
        assert_eq!(decode(&[0, 0, 128, 63, 0, 0, 0, 191]).unwrap(), [1.0, -0.5]);
        assert!(decode(&[]).is_err());
        assert!(decode(&[0; 5]).is_err());
        assert!(decode(&f32::NAN.to_le_bytes()).is_err());
    }
}
