/// A coarse, transient indicator for an active native audio source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioInputLevel {
    Waiting,
    NoAudio,
    Quiet,
    Low,
    Medium,
    High,
}

impl AudioInputLevel {
    fn from_peak(peak: f32) -> Option<Self> {
        if !peak.is_finite() || peak < 0.004 {
            None
        } else if peak < 0.05 {
            Some(Self::Low)
        } else if peak < 0.25 {
            Some(Self::Medium)
        } else {
            Some(Self::High)
        }
    }
}

const NO_FRAMES_SECONDS: f64 = 1.0;
const SIGNAL_HOLD_SECONDS: f64 = 0.6;
const LEVEL_REFRESH_SECONDS: f64 = 0.25;

pub(crate) struct InputMeter {
    started_at: f64,
    received_frames: u64,
    last_frame_at: Option<f64>,
    last_signal: Option<(f64, AudioInputLevel)>,
    displayed: AudioInputLevel,
    last_change: f64,
}

impl InputMeter {
    pub(crate) fn new(now: f64) -> Self {
        Self {
            started_at: now,
            received_frames: 0,
            last_frame_at: None,
            last_signal: None,
            displayed: AudioInputLevel::Waiting,
            last_change: now,
        }
    }

    pub(crate) fn displayed(&self) -> AudioInputLevel {
        self.displayed
    }

    pub(crate) fn observe(&mut self, now: f64, received_frames: u64, peak: f32) {
        if received_frames != self.received_frames {
            self.received_frames = received_frames;
            self.last_frame_at = Some(now);
            if let Some(level) = AudioInputLevel::from_peak(peak) {
                self.last_signal = Some((now, level));
            }
        }
        // The ingress peak can outlive its last callback. Use observed frame
        // progress, independently of model processing, to expire it.
        let waiting = now - self.started_at < NO_FRAMES_SECONDS;
        let next = match self.last_frame_at {
            None if waiting => AudioInputLevel::Waiting,
            None => AudioInputLevel::NoAudio,
            Some(at) if now - at >= NO_FRAMES_SECONDS => AudioInputLevel::NoAudio,
            Some(_) => match self.last_signal {
                Some((at, level)) if now - at < SIGNAL_HOLD_SECONDS => level,
                _ if waiting => AudioInputLevel::Waiting,
                _ => AudioInputLevel::Quiet,
            },
        };
        if next != self.displayed && now - self.last_change >= LEVEL_REFRESH_SECONDS {
            self.displayed = next;
            self.last_change = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_callbacks_are_distinct_from_receiving_silent_pcm() {
        let mut meter = InputMeter::new(0.0);
        meter.observe(0.5, 0, 0.0);
        assert_eq!(meter.displayed(), AudioInputLevel::Waiting);
        meter.observe(1.25, 0, 0.0);
        assert_eq!(meter.displayed(), AudioInputLevel::NoAudio);
        meter.observe(1.75, 1, 0.0);
        assert_eq!(meter.displayed(), AudioInputLevel::Quiet);
        meter.observe(2.25, 2, 0.01);
        assert_eq!(meter.displayed(), AudioInputLevel::Low);
        // Reading the same peak again cannot keep the level alive.
        meter.observe(3.5, 2, 0.01);
        assert_eq!(meter.displayed(), AudioInputLevel::NoAudio);
    }

    #[test]
    fn short_silence_keeps_the_last_signal_and_updates_stay_bounded() {
        let mut meter = InputMeter::new(0.0);
        meter.observe(0.5, 10, 0.4);
        assert_eq!(meter.displayed(), AudioInputLevel::High);
        meter.observe(0.625, 12, 0.06);
        assert_eq!(meter.displayed(), AudioInputLevel::High);
        meter.observe(0.875, 15, 0.0);
        assert_eq!(meter.displayed(), AudioInputLevel::Medium);
        meter.observe(1.375, 20, f32::NAN);
        assert_eq!(meter.displayed(), AudioInputLevel::Quiet);
    }
}
