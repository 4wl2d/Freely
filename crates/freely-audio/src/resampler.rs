use crate::ingress::{AudioCaptureError, CapturedAudio, PCM_RING_CAPACITY, VALID_SAMPLE_RATES};

pub const TARGET_SAMPLE_RATE: f64 = freely_stt::LOCAL_SAMPLE_RATE as f64;
const REALTIME_SAMPLE_RATE: f64 = 24_000.0;

struct LowPassSection {
    feedforward: [f64; 3],
    feedback: [f64; 2],
    state: [f64; 2],
}

impl LowPassSection {
    fn new(sample_rate: f64, cutoff: f64, q: f64) -> Self {
        let frequency = std::f64::consts::TAU * cutoff / sample_rate;
        let (sin, cos) = frequency.sin_cos();
        let alpha = sin / (2.0 * q);
        let gain = (1.0 - cos) / (1.0 + alpha);
        Self {
            feedforward: [gain * 0.5, gain, gain * 0.5],
            feedback: [-2.0 * cos / (1.0 + alpha), (1.0 - alpha) / (1.0 + alpha)],
            state: [0.0; 2],
        }
    }

    fn apply(&mut self, sample: f64) -> f64 {
        let output = self.feedforward[0] * sample + self.state[0];
        self.state[0] = self.feedforward[1] * sample - self.feedback[0] * output + self.state[1];
        self.state[1] = self.feedforward[2] * sample - self.feedback[1] * output;
        output
    }
}

/// Resamples mono audio with persistent fractional phase and scratch buffers.
/// A sixth-order Butterworth filter attenuates frequencies above the speech band before downsampling.
pub struct AudioNormalizer {
    output_rate: f64,
    input_rate: f64,
    phase: f64,
    /// Small 4-sample history window for seamless cubic interpolation across chunk boundaries.
    history: [f32; 4],
    history_valid: bool,
    /// Reusable preallocated scratch buffer (avoiding per-frame heap allocation).
    scratch: Vec<f32>,
    /// Reusable padded input buffer `[history..., samples...]`.
    work_in: Vec<f32>,
    low_pass: Option<[LowPassSection; 3]>,
}

impl Default for AudioNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioNormalizer {
    /// Normalize mono audio to 16 kHz.
    pub fn new() -> Self {
        Self::with_output_rate(TARGET_SAMPLE_RATE)
    }

    /// Normalize mono audio to 24 kHz.
    pub fn for_24khz() -> Self {
        Self::with_output_rate(REALTIME_SAMPLE_RATE)
    }

    fn with_output_rate(output_rate: f64) -> Self {
        Self {
            output_rate,
            input_rate: 0.0,
            phase: 0.0,
            history: [0.0; 4],
            history_valid: false,
            scratch: Vec::with_capacity(4_096),
            work_in: Vec::with_capacity(16_384),
            low_pass: None,
        }
    }

    pub fn convert(&mut self, frame: &CapturedAudio) -> Result<Vec<f32>, AudioCaptureError> {
        let slice = self.convert_into_scratch(frame)?;
        Ok(slice.to_vec())
    }

    pub fn convert_into_scratch<'a>(
        &'a mut self,
        frame: &'a CapturedAudio,
    ) -> Result<&'a [f32], AudioCaptureError> {
        if !VALID_SAMPLE_RATES.contains(&frame.sample_rate)
            || frame.samples.len() > PCM_RING_CAPACITY
        {
            return Err(AudioCaptureError::InvalidFormat);
        }
        if (frame.sample_rate - self.output_rate).abs() < 1e-6 {
            if self.input_rate != 0.0 {
                self.reset();
            }
            // Keep the native-rate fast path allocation-free for valid PCM.
            // Invalid device samples must be silent at every input rate.
            if frame.samples.iter().all(|sample| sample.is_finite()) {
                return Ok(&frame.samples);
            }
            self.scratch.clear();
            self.scratch
                .extend(frame.samples.iter().copied().map(sanitize));
            return Ok(&self.scratch);
        }

        if (self.input_rate - frame.sample_rate).abs() > 1e-6 {
            self.reset();
            self.input_rate = frame.sample_rate;
            if self.input_rate > self.output_rate {
                // Leave the upper fifth of the output band for filter roll-off.
                let cutoff = self.output_rate * 2.0 / 5.0;
                self.low_pass = Some(std::array::from_fn(|index| {
                    let pole = (2 * index + 1) as f64 * std::f64::consts::PI / 12.0;
                    LowPassSection::new(self.input_rate, cutoff, 1.0 / (2.0 * pole.cos()))
                }));
            }
        }

        let input = &frame.samples;
        if input.is_empty() {
            self.scratch.clear();
            return Ok(&self.scratch);
        }

        let step = frame.sample_rate / self.output_rate;

        // Build contiguous [4 history samples | current input] in reusable work buffer.
        self.work_in.clear();
        if self.history_valid {
            self.work_in.extend_from_slice(&self.history);
        } else {
            let first = sanitize(input[0]);
            self.work_in
                .extend_from_slice(&[first, first, first, first]);
        }
        for &sample in input {
            let mut sample = f64::from(sanitize(sample));
            if let Some(sections) = &mut self.low_pass {
                for filter in sections {
                    sample = filter.apply(sample);
                }
            }
            self.work_in.push(sample as f32);
        }
        let n_in = input.len();
        let offset = 4usize;

        self.scratch.clear();
        let expected = ((n_in as f64) / step).ceil() as usize + 4;
        self.scratch.reserve(expected);

        let limit = n_in as f64;
        let mut pos = self.phase;
        while pos < limit {
            let i = pos.floor() as usize;
            let frac = (pos - (i as f64)) as f32;
            let idx = offset + i;

            let y0 = self.work_in[idx - 1];
            let y1 = self.work_in[idx];
            let y2 = if idx + 1 < self.work_in.len() {
                self.work_in[idx + 1]
            } else {
                y1
            };
            let y3 = if idx + 2 < self.work_in.len() {
                self.work_in[idx + 2]
            } else {
                y2
            };

            // Catmull-Rom cubic Hermite interpolation (exact on DC & smooth on audio sine waves).
            let sample = catmull_rom(y0, y1, y2, y3, frac);
            self.scratch
                .push(if sample.is_finite() { sample } else { 0.0 });
            pos += step;
        }
        self.phase = pos - limit;

        // Save trailing 4 samples as history for the next frame.
        let total = self.work_in.len();
        self.history
            .copy_from_slice(&self.work_in[total - 4..total]);
        self.history_valid = true;

        Ok(&self.scratch)
    }

    pub fn reset(&mut self) {
        self.input_rate = 0.0;
        self.phase = 0.0;
        self.history = [0.0; 4];
        self.history_valid = false;
        self.scratch.clear();
        self.work_in.clear();
        self.low_pass = None;
    }
}

#[inline]
fn sanitize(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn catmull_rom(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * y1)
        + (-y0 + y2) * t
        + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
        + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3)
}
