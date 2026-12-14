//! Bounded numeric measurements and per-source audio continuity. Native
//! process measurements and diagnostic output belong in `freely-diag`.

use crate::domain::{AudioDiscontinuity, AudioFrame, AudioSource, DiscontinuityCause, SourceEpoch};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricSnapshot {
    pub count: u64,
    pub retained_samples: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub maximum: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct BoundedMetric {
    samples: Vec<f64>,
    cursor: usize,
    count: u64,
    capacity: usize,
}

impl Default for BoundedMetric {
    fn default() -> Self {
        Self::new(1_024)
    }
}

impl BoundedMetric {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples: Vec::with_capacity(cap.min(4_096)),
            cursor: 0,
            count: 0,
            capacity: cap,
        }
    }

    pub fn record(&mut self, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        self.count = self.count.wrapping_add(1);
        if self.samples.len() < self.capacity {
            self.samples.push(value);
        } else {
            self.samples[self.cursor] = value;
            self.cursor = (self.cursor + 1) % self.capacity;
        }
    }

    pub fn snapshot(&self) -> MetricSnapshot {
        let mut sorted = self.samples.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let percentile = |fraction: f64| -> Option<f64> {
            if sorted.is_empty() {
                return None;
            }
            let idx = ((sorted.len() as f64) * fraction).ceil() as usize;
            Some(sorted[idx.saturating_sub(1).min(sorted.len() - 1)])
        };
        MetricSnapshot {
            count: self.count,
            retained_samples: self.samples.len(),
            p50: percentile(0.5),
            p95: percentile(0.95),
            maximum: sorted.last().copied(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct AudioTimeline {
    last_end_time: Option<f64>,
    processed_frames: u64,
    source_ends: HashMap<AudioSource, (SourceEpoch, f64)>,
}

impl AudioTimeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_end_time(&self) -> Option<f64> {
        self.last_end_time
    }

    pub fn processed_frames(&self) -> u64 {
        self.processed_frames
    }

    pub fn observe(&mut self, frame: &AudioFrame) -> Option<AudioDiscontinuity> {
        if !frame.timestamp.is_finite()
            || frame.timestamp < 0.0
            || !frame.format.sample_rate.is_finite()
            || frame.format.sample_rate <= 0.0
            || frame.format.channels == 0
        {
            return None;
        }
        let end = frame.timestamp + frame.duration();
        let gap = match self.source_ends.get(&frame.source) {
            Some(&(epoch, prev_end))
                if epoch == frame.stream_epoch && frame.timestamp - prev_end > 0.002 =>
            {
                Some(AudioDiscontinuity {
                    source: frame.source,
                    stream_epoch: frame.stream_epoch,
                    start_time: prev_end,
                    end_time: frame.timestamp,
                    cause: DiscontinuityCause::Overflow,
                    lost_duration: None,
                })
            }
            _ => None,
        };
        self.last_end_time = Some(end);
        self.source_ends
            .insert(frame.source, (frame.stream_epoch, end));
        self.processed_frames = self.processed_frames.wrapping_add(1);
        gap
    }
}
