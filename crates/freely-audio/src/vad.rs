use std::collections::VecDeque;

/// Bounded, time-preserving voice activity detector for normalized mono PCM.
/// - Microphone floor: `0.004`
/// - System audio floor: `0.001`
/// - Preroll: 200 ms (`3,200` samples @ 16 kHz)
/// - Silence end: 450 ms (`7,200` samples @ 16 kHz)
/// - Maximum window: 15.0 s (`240,000` samples @ 16 kHz)
pub struct SpeechWindow {
    pub samples: Vec<f32>,
    preroll: VecDeque<f32>,
    start_time: f64,
    represented_end: f64,
    speech_end: f64,
    silence_samples: usize,
    speech_samples: usize,
    noise_rms: f32,
    pub rms_floor: f32,
}

impl SpeechWindow {
    pub const SAMPLE_RATE: f64 = crate::resampler::TARGET_SAMPLE_RATE;
    pub const MAXIMUM_SAMPLES: usize = 15 * freely_stt::LOCAL_SAMPLE_RATE;
    pub const PREROLL_SAMPLES: usize = 3_200;
    pub const ENDING_SILENCE_SAMPLES: usize = 7_200;

    pub fn new(rms_floor: f32) -> Self {
        let clamped = if rms_floor.is_finite() {
            rms_floor.clamp(0.0001, 0.004)
        } else {
            0.004
        };
        Self {
            samples: Vec::with_capacity(Self::MAXIMUM_SAMPLES),
            preroll: VecDeque::with_capacity(Self::PREROLL_SAMPLES),
            start_time: 0.0,
            represented_end: 0.0,
            speech_end: 0.0,
            silence_samples: 0,
            speech_samples: 0,
            noise_rms: 0.001,
            rms_floor: clamped,
        }
    }

    pub fn local_default() -> Self {
        Self::new(0.004)
    }

    pub fn system_default() -> Self {
        Self::new(0.001)
    }

    pub fn active(&self) -> bool {
        !self.samples.is_empty()
    }

    pub fn should_finalize(&self) -> bool {
        self.active()
            && (self.silence_samples >= Self::ENDING_SILENCE_SAMPLES
                || self.samples.len() >= Self::MAXIMUM_SAMPLES)
    }

    pub fn can_decode(&self) -> bool {
        self.speech_samples >= 2_560 && self.samples.len() >= 5_120
    }

    pub fn start_time(&self) -> f64 {
        self.start_time
    }

    pub fn represented_end(&self) -> f64 {
        self.represented_end
    }

    pub fn speech_end(&self) -> f64 {
        self.speech_end
    }

    /// Append a normalized block. The pipeline splits native frames at the
    /// window boundary so the next utterance can consume any remainder.
    pub fn append(&mut self, chunk: &[f32], timestamp: f64) {
        if chunk.is_empty() || self.samples.len() >= Self::MAXIMUM_SAMPLES {
            return;
        }
        let sum_sq: f32 = chunk.iter().map(|&x| x * x).sum();
        let rms = (sum_sq / (chunk.len() as f32)).sqrt();
        let threshold = self.rms_floor.max((self.noise_rms * 3.0).min(0.012));
        let speech = rms >= threshold;

        if !self.active() {
            if !speech {
                self.noise_rms = self.noise_rms * 0.98 + rms * 0.02;
                let tail = &chunk[chunk.len().saturating_sub(Self::PREROLL_SAMPLES)..];
                let discard =
                    (self.preroll.len() + tail.len()).saturating_sub(Self::PREROLL_SAMPLES);
                self.preroll.drain(..discard);
                self.preroll.extend(tail.iter().copied());
                return;
            }
            let preroll_len = self.preroll.len();
            self.samples.clear();
            self.samples.extend(self.preroll.drain(..));
            self.start_time = timestamp - (preroll_len as f64) / Self::SAMPLE_RATE;
        }

        let available = Self::MAXIMUM_SAMPLES.saturating_sub(self.samples.len());
        let take = chunk.len().min(available);
        self.samples.extend_from_slice(&chunk[..take]);
        self.represented_end = self.start_time + (self.samples.len() as f64) / Self::SAMPLE_RATE;

        if speech {
            self.speech_samples += take;
            self.silence_samples = 0;
            self.speech_end = timestamp + (take as f64) / Self::SAMPLE_RATE;
        } else {
            self.silence_samples += take;
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.preroll.clear();
        self.silence_samples = 0;
        self.speech_samples = 0;
        self.start_time = 0.0;
        self.represented_end = 0.0;
        self.speech_end = 0.0;
    }
}
