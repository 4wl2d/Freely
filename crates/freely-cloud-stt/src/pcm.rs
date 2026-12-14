//! Native-rate capture to mono signed 16-bit little-endian audio.
//!
//! A capture discontinuity retires the current audio timeline. Provider-only
//! rotations may preserve the resampler when the native frames are continuous.

use freely_audio::{AudioNormalizer, CapturedAudio, StreamingSpeechInput, StreamingSpeechOutput};
use freely_stt::{CloudSpeechError, SttError};
use tokio::sync::mpsc;

pub(super) const SAMPLE_RATE: u32 = freely_audio::resampler::TARGET_SAMPLE_RATE as u32;
// Several providers explicitly negotiate pcm_16000 or LINEAR16 at 16 kHz.
// A new default resampler rate would require configuring them separately.
const _: () = assert!(SAMPLE_RATE == 16_000);
pub(super) const CHUNK_BYTES: usize = SAMPLE_RATE as usize / 10 * 2;

pub(super) fn sample(value: f32) -> i16 {
    let value = if value.is_finite() { value } else { 0.0 };
    (value.clamp(-1.0, 1.0) * 32_768.0).round() as i16
}

pub(super) fn append(packet: &mut Vec<u8>, samples: &[f32]) {
    packet.reserve(samples.len() * 2);
    for &value in samples {
        packet.extend_from_slice(&sample(value).to_le_bytes());
    }
}

fn check_timestamp(frame: &CapturedAudio) -> Result<(), CloudSpeechError> {
    // The source pipeline clips pre-session samples before exposing the frame.
    if !frame.timestamp.is_finite() || frame.timestamp < 0.0 {
        return Err(CloudSpeechError::InvalidAudio);
    }
    Ok(())
}

pub(super) fn normalize<'a>(
    normalizer: &'a mut AudioNormalizer,
    frame: &'a CapturedAudio,
) -> Result<&'a [f32], CloudSpeechError> {
    check_timestamp(frame)?;
    normalizer
        .convert_into_scratch(frame)
        .map_err(|_| CloudSpeechError::InvalidAudio)
}

/// No remote session is needed until a nonempty frame starts a new timeline.
pub(super) async fn first_audio(
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
) -> Result<Option<CapturedAudio>, CloudSpeechError> {
    while let Some(command) = input.recv().await {
        if let StreamingSpeechInput::Audio(frame) = command {
            if !frame.samples.is_empty() {
                check_timestamp(&frame)?;
                return Ok(Some(frame));
            }
        }
    }
    Ok(None)
}

/// Packetize whole capture frames at 16 kHz. The provider still decides how
/// much buffered audio to send and whether to flush it at a boundary.
pub(super) struct PcmPackets {
    normalizer: AudioNormalizer,
    max_samples: usize,
}

impl PcmPackets {
    pub(super) fn new(max_samples: usize) -> Self {
        Self {
            normalizer: AudioNormalizer::new(),
            max_samples,
        }
    }

    pub(super) fn reset(&mut self) {
        self.normalizer.reset();
    }

    /// Replace a frame buffer. Batched transports can reuse this storage for
    /// every capture frame while ownership of each outgoing chunk is separate.
    pub(super) fn encode_into(
        &mut self,
        frame: &CapturedAudio,
        packet: &mut Vec<u8>,
    ) -> Result<(), CloudSpeechError> {
        packet.clear();
        let samples = normalize(&mut self.normalizer, frame)?;
        if samples.len() > self.max_samples {
            return Err(CloudSpeechError::InvalidAudio);
        }
        append(packet, samples);
        Ok(())
    }

    pub(super) async fn first_packet(
        &mut self,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
    ) -> Result<Option<(f64, Vec<u8>)>, SttError> {
        while let Some(command) = input.recv().await {
            if output.is_cancelled() {
                return Err(SttError::Cancelled);
            }
            match command {
                StreamingSpeechInput::Audio(frame) => {
                    let mut packet = Vec::new();
                    self.encode_into(&frame, &mut packet)?;
                    if output.is_cancelled() {
                        return Err(SttError::Cancelled);
                    }
                    if !packet.is_empty() {
                        return Ok(Some((frame.timestamp, packet)));
                    }
                }
                StreamingSpeechInput::Discontinuity(_) => self.reset(),
                StreamingSpeechInput::Finalize => {}
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_samples_are_clipped_and_nonfinite_values_are_silent() {
        let mut encoded = vec![0xab, 0xcd];
        append(
            &mut encoded,
            &[-2.0, -0.5, f32::NAN, f32::INFINITY, 0.5, 1.0],
        );
        assert_eq!(
            encoded,
            [0xab, 0xcd, 0, 128, 0, 192, 0, 0, 0, 0, 0, 64, 255, 127]
        );
    }

    #[test]
    fn packet_limit_applies_to_resampled_audio() {
        let mut packets = PcmPackets::new(SAMPLE_RATE as usize);
        let mut frame = CapturedAudio {
            samples: vec![0.25; 8000],
            sample_rate: 8000.0,
            ..Default::default()
        };
        let mut packet = Vec::new();
        packets.encode_into(&frame, &mut packet).unwrap();
        assert_eq!(packet.len(), 32_000);
        frame.samples.push(0.0);
        assert_eq!(
            packets.encode_into(&frame, &mut packet),
            Err(CloudSpeechError::InvalidAudio)
        );
        assert!(packet.is_empty());
        frame.samples.clear();
        frame.timestamp = -0.5;
        assert_eq!(
            packets.encode_into(&frame, &mut packet),
            Err(CloudSpeechError::InvalidAudio)
        );
    }
}
