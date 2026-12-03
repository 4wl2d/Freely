use freely_audio::{
    AudioNormalizer, SpeechWindow, StreamingSpeechInput, StreamingSpeechOutput,
    StreamingSpeechSource,
};
use freely_core::AudioSource;
use freely_stt::{CloudSpeechError, SttError};
use tokio::sync::mpsc;

const WAVE_SAMPLE_RATE: u32 = SpeechWindow::SAMPLE_RATE as u32;
const BLOCK_SAMPLES: usize = WAVE_SAMPLE_RATE as usize / 50;
const WAVE_HEADER_BYTES: u32 = 44;

pub(super) struct Utterance {
    pub(super) start_seconds: f64,
    pub(super) duration_seconds: f64,
    pub(super) wave: Vec<u8>,
}

pub(super) async fn collect(
    source: StreamingSpeechSource,
    mut input: mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
    send: mpsc::Sender<Utterance>,
) -> Result<(), SttError> {
    let mut assembler = UtteranceAssembler::new(source.source);
    let mut normalizer = AudioNormalizer::new();
    let mut origin = None;
    let mut cursor = 0u64;
    while let Some(command) = input.recv().await {
        if output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        match command {
            StreamingSpeechInput::Audio(frame) => {
                if !frame.timestamp.is_finite() {
                    return Err(CloudSpeechError::InvalidAudio.into());
                }
                let samples = normalizer
                    .convert_into_scratch(&frame)
                    .map_err(|_| CloudSpeechError::InvalidAudio)?;
                let skip = ((-frame.timestamp * SpeechWindow::SAMPLE_RATE).ceil() as usize)
                    .min(samples.len());
                let mut samples = &samples[skip..];
                if samples.is_empty() {
                    continue;
                }
                let origin = *origin.get_or_insert_with(|| {
                    (frame.timestamp + skip as f64 / SpeechWindow::SAMPLE_RATE).max(0.0)
                });
                while !samples.is_empty() {
                    let timestamp = origin + cursor as f64 / SpeechWindow::SAMPLE_RATE;
                    let consumed = assembler.append(samples, timestamp);
                    cursor += consumed as u64;
                    samples = &samples[consumed..];
                    if assembler.window.should_finalize() {
                        send_utterance(assembler.finish(), output, &send).await?;
                    }
                }
            }
            StreamingSpeechInput::Finalize => {
                assembler.flush_block();
                send_utterance(assembler.finish(), output, &send).await?;
            }
            StreamingSpeechInput::Discontinuity(_) => {
                // Incomplete capture cannot be joined across a gap or sent on its own.
                assembler = UtteranceAssembler::new(source.source);
                normalizer.reset();
                origin = None;
                cursor = 0;
            }
        }
    }
    Ok(())
}

async fn send_utterance(
    utterance: Option<Utterance>,
    output: &StreamingSpeechOutput,
    send: &mpsc::Sender<Utterance>,
) -> Result<(), SttError> {
    if let Some(utterance) = utterance {
        if output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        send.send(utterance)
            .await
            .map_err(|_| CloudSpeechError::Disconnected)?;
    }
    Ok(())
}

struct UtteranceAssembler {
    window: SpeechWindow,
    block: [f32; BLOCK_SAMPLES],
    block_len: usize,
    block_start: f64,
}

impl UtteranceAssembler {
    fn new(source: AudioSource) -> Self {
        Self {
            window: match source {
                AudioSource::LocalUser => SpeechWindow::local_default(),
                AudioSource::SystemAudio => SpeechWindow::system_default(),
            },
            block: [0.0; BLOCK_SAMPLES],
            block_len: 0,
            block_start: 0.0,
        }
    }

    fn append(&mut self, samples: &[f32], timestamp: f64) -> usize {
        if self.block_len == 0 {
            self.block_start = timestamp;
        }
        let count = (BLOCK_SAMPLES - self.block_len).min(samples.len());
        let end = self.block_len + count;
        for (target, &sample) in self.block[self.block_len..end].iter_mut().zip(samples) {
            *target = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        self.block_len = end;
        if self.block_len == BLOCK_SAMPLES {
            self.flush_block();
        }
        count
    }

    fn flush_block(&mut self) {
        self.window
            .append(&self.block[..self.block_len], self.block_start);
        self.block_len = 0;
    }

    fn finish(&mut self) -> Option<Utterance> {
        let utterance = self.window.can_decode().then(|| {
            let start = self.window.start_time();
            // Keep captured preroll, but omit silence collected to detect the end.
            let speech_span = self.window.speech_end() - start;
            let samples = (speech_span * SpeechWindow::SAMPLE_RATE).round() as usize;
            let samples = &self.window.samples[..samples.min(self.window.samples.len())];
            Utterance {
                start_seconds: start.max(0.0),
                duration_seconds: samples.len() as f64 / SpeechWindow::SAMPLE_RATE,
                wave: encode_wave(samples),
            }
        });
        self.window.reset();
        utterance
    }
}

pub(super) fn synthetic_probe_wave() -> Vec<u8> {
    encode_wave(&[0.0; WAVE_SAMPLE_RATE as usize / 2])
}

fn encode_wave(samples: &[f32]) -> Vec<u8> {
    // SpeechWindow bounds the payload to 240,000 mono PCM16 samples.
    let pcm_bytes = samples.len() as u32 * 2;
    let mut wave = Vec::with_capacity((WAVE_HEADER_BYTES + pcm_bytes) as usize);
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&(WAVE_HEADER_BYTES - 8 + pcm_bytes).to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wave.extend_from_slice(&1u16.to_le_bytes()); // PCM format tag
    wave.extend_from_slice(&1u16.to_le_bytes()); // mono channel
    wave.extend_from_slice(&WAVE_SAMPLE_RATE.to_le_bytes());
    wave.extend_from_slice(&(WAVE_SAMPLE_RATE * 2).to_le_bytes());
    wave.extend_from_slice(&2u16.to_le_bytes()); // block alignment
    wave.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&pcm_bytes.to_le_bytes());
    for &sample in samples {
        let pcm = (sample.clamp(-1.0, 1.0) * 32_768.0).round() as i16;
        wave.extend_from_slice(&pcm.to_le_bytes());
    }
    wave
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_has_a_canonical_mono_pcm16_header_and_no_padding() {
        let wave = encode_wave(&[-1.0, 0.0, 1.0]);
        assert_eq!(&wave[..4], b"RIFF");
        assert_eq!(&wave[4..8], &42u32.to_le_bytes());
        assert_eq!(&wave[8..16], b"WAVEfmt ");
        assert_eq!(&wave[20..24], &[1, 0, 1, 0]);
        assert_eq!(&wave[24..28], &16_000u32.to_le_bytes());
        assert_eq!(&wave[32..36], &[2, 0, 16, 0]);
        assert_eq!(&wave[36..44], &[b'd', b'a', b't', b'a', 6, 0, 0, 0]);
        assert_eq!(&wave[44..], &[0, 0x80, 0, 0, 0xff, 0x7f]);
    }

    #[test]
    fn split_capture_frames_close_only_after_silence_and_trim_the_silence() {
        let mut assembler = UtteranceAssembler::new(AudioSource::LocalUser);
        let start = 2.0;
        let mut blocks = 0;
        let mut append_block = |assembler: &mut UtteranceAssembler, sample| {
            let timestamp = start + blocks as f64 * 0.02;
            assert_eq!(assembler.append(&[sample; 160], timestamp), 160);
            assert_eq!(assembler.append(&[sample; 160], timestamp + 0.01), 160);
            blocks += 1;
        };
        append_block(&mut assembler, 0.0);
        for _ in 0..20 {
            append_block(&mut assembler, 0.25);
        }
        for _ in 0..22 {
            append_block(&mut assembler, 0.0);
            assert!(!assembler.window.should_finalize());
        }
        append_block(&mut assembler, 0.0);
        assert!(assembler.window.should_finalize());

        let utterance = assembler.finish().unwrap();
        assert!((utterance.start_seconds - start).abs() < 1e-9);
        assert!((utterance.duration_seconds - 0.42).abs() < 1e-9);
        assert_eq!(
            utterance.wave.len(),
            WAVE_HEADER_BYTES as usize + 21 * 320 * 2
        );
        assert!(assembler.finish().is_none());
    }
}
