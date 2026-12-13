use parking_lot::Mutex;
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use thiserror::Error;

pub const MAX_RING_FRAMES: usize = 256;
/// Preallocated circular PCM ring capacity (2 s @ up to 384 kHz = 768,000 samples -> 3 MiB flat).
pub const PCM_RING_CAPACITY: usize = 768_000;
const WRITING: u8 = 1;
const CLOSED: u8 = 2;

#[derive(Debug, Clone, Default)]
pub struct CapturedAudio {
    pub samples: Vec<f32>,
    pub sample_rate: f64,
    pub timestamp: f64,
    pub sequence: u64,
}

impl CapturedAudio {
    pub fn duration(&self) -> f64 {
        if self.sample_rate <= 0.0 {
            0.0
        } else {
            (self.samples.len() as f64) / self.sample_rate
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioIngressSnapshot {
    pub queued_seconds: f64,
    pub dropped_seconds: f64,
    pub received_frames: u64,
    pub peak: f32,
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturedAudioLoss {
    pub start_time: f64,
    pub end_time: f64,
    pub duration: f64,
}

#[derive(Debug, Clone, Default)]
pub struct AudioIngressBatch {
    pub frames: Vec<CapturedAudio>,
    pub losses: Vec<CapturedAudioLoss>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioCaptureError {
    #[error("Permission denied. Enable capture in System Settings, then resume.")]
    Denied,
    #[error("The selected microphone is unavailable. Choose an available microphone.")]
    NoDevice,
    #[error("The selected meeting application is unavailable. Select it again when running.")]
    NoApplication,
    #[error("The audio format could not be converted. Choose another device.")]
    InvalidFormat,
    #[error("{0}")]
    Configuration(String),
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum RealtimeCaptureFailure {
    InvalidFormat = 1,
    InvalidTimestamp = 2,
    ConcurrentCallbacks = 3,
}

impl RealtimeCaptureFailure {
    fn message(code: u8) -> Option<&'static str> {
        match code {
            1 => Some("The audio format could not be converted. Choose another device."),
            2 => Some("The source clock does not match the session timeline. Resume the source."),
            3 => Some(
                "Multiple callbacks attempted to publish to one audio source. Resume the source.",
            ),
            _ => None,
        }
    }
}

/// Lock-free seqlock-style loss-envelope mailbox matching Swift's `AudioLossMailbox`.
/// Single producer writes without waiting; single worker consumer drains atomically.
struct AudioLossMailbox {
    version: AtomicU64,
    count: AtomicU64,
    acknowledged: AtomicU64,
    first_bits: AtomicU64,
    last_bits: AtomicU64,
    total_bits: AtomicU64,
    consumed_bits: AtomicU64,
}

impl AudioLossMailbox {
    fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            count: AtomicU64::new(0),
            acknowledged: AtomicU64::new(0),
            first_bits: AtomicU64::new(0),
            last_bits: AtomicU64::new(0),
            total_bits: AtomicU64::new(0),
            consumed_bits: AtomicU64::new(0),
        }
    }

    fn total_duration(&self) -> f64 {
        f64::from_bits(self.total_bits.load(Ordering::SeqCst))
    }

    fn record(&self, timestamp: f64, duration: f64) {
        let old_ver = self.version.load(Ordering::SeqCst);
        self.version
            .store(old_ver.wrapping_add(1), Ordering::SeqCst);
        let old_count = self.count.load(Ordering::SeqCst);
        if self.acknowledged.load(Ordering::SeqCst) == old_count {
            self.first_bits.store(timestamp.to_bits(), Ordering::SeqCst);
            self.last_bits
                .store((timestamp + duration).to_bits(), Ordering::SeqCst);
        } else {
            let cur_first = f64::from_bits(self.first_bits.load(Ordering::SeqCst));
            let cur_last = f64::from_bits(self.last_bits.load(Ordering::SeqCst));
            self.first_bits
                .store(timestamp.min(cur_first).to_bits(), Ordering::SeqCst);
            self.last_bits.store(
                (timestamp + duration).max(cur_last).to_bits(),
                Ordering::SeqCst,
            );
        }
        let next_total = self.total_duration() + duration;
        self.total_bits
            .store(next_total.to_bits(), Ordering::SeqCst);
        self.count
            .store(old_count.wrapping_add(1), Ordering::SeqCst);
        self.version
            .store(old_ver.wrapping_add(2), Ordering::SeqCst);
    }

    fn consume(&self) -> Option<CapturedAudioLoss> {
        let before = self.version.load(Ordering::SeqCst);
        if before & 1 != 0 {
            return None;
        }
        let first = f64::from_bits(self.first_bits.load(Ordering::SeqCst));
        let last = f64::from_bits(self.last_bits.load(Ordering::SeqCst));
        let total = self.total_duration();
        let captured_count = self.count.load(Ordering::SeqCst);
        if before != self.version.load(Ordering::SeqCst) {
            return None;
        }
        let previous = f64::from_bits(self.consumed_bits.load(Ordering::SeqCst));
        self.consumed_bits.store(total.to_bits(), Ordering::SeqCst);
        self.acknowledged.store(captured_count, Ordering::SeqCst);
        if total > previous {
            Some(CapturedAudioLoss {
                start_time: first,
                end_time: last,
                duration: total - previous,
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Default)]
struct FrameMeta {
    sample_start: usize,
    sample_count: usize,
    sample_rate: f64,
    timestamp: f64,
    sequence: u64,
    duration_ns: u64,
}

/// A nonblocking, allocation-free check for whether a source may admit audio.
pub type AudioAdmission = Arc<dyn Fn() -> bool + Send + Sync>;

/// Wait-free preallocated SPSC ring buffer per audio source.
///
/// - **Zero heap allocation** on the producer audio callback (`offer`).
/// - Fixed 256 frame metadata slots + preallocated circular `f32` PCM buffer (`PCM_RING_CAPACITY`).
/// - Hard duration cap (`<= 2.0 s`), dropping newest arriving frame on overflow and publishing exact
///   loss duration to the lock-free `AudioLossMailbox`.
/// - `close()` races cleanly with producer & consumer via atomic state and drains unread slots.
pub struct AudioIngress {
    pcm_ring: Box<[UnsafeCell<f32>]>,
    meta_slots: Box<[Cell<FrameMeta>; MAX_RING_FRAMES]>,
    pcm_write: AtomicU64,
    pcm_read: AtomicU64,
    frame_write: AtomicU64,
    frame_read: AtomicU64,
    published_ns: AtomicU64,
    consumed_ns: AtomicU64,
    received_frames: AtomicU64,
    peak_bits: AtomicU32,
    producer_state: AtomicU8,
    realtime_failure: AtomicU8,
    losses: AudioLossMailbox,
    failure: Mutex<Option<String>>,
    /// Serializes consumer/closer reads so `close()` from a control thread cannot race `drain_batch()`.
    consumer_guard: Mutex<()>,
    admission: Option<AudioAdmission>,
    pub maximum_duration: f64,
    maximum_ns: u64,
}

// SAFETY: The producer state allows one writer. Published slots are immutable until
// the consumer releases them. The consumer mutex serializes reads and close.
unsafe impl Sync for AudioIngress {}

impl Default for AudioIngress {
    fn default() -> Self {
        Self::new(2.0)
    }
}

impl AudioIngress {
    pub fn new(maximum_duration: f64) -> Self {
        let duration = if maximum_duration.is_finite() {
            maximum_duration.clamp(0.02, 2.0)
        } else {
            2.0
        };
        let maximum_ns = (duration * 1_000_000_000.0).round() as u64;
        Self {
            pcm_ring: (0..PCM_RING_CAPACITY)
                .map(|_| UnsafeCell::new(0.0))
                .collect(),
            meta_slots: Box::new(std::array::from_fn(|_| Cell::new(FrameMeta::default()))),
            pcm_write: AtomicU64::new(0),
            pcm_read: AtomicU64::new(0),
            frame_write: AtomicU64::new(0),
            frame_read: AtomicU64::new(0),
            published_ns: AtomicU64::new(0),
            consumed_ns: AtomicU64::new(0),
            received_frames: AtomicU64::new(0),
            peak_bits: AtomicU32::new(0),
            producer_state: AtomicU8::new(0),
            realtime_failure: AtomicU8::new(0),
            losses: AudioLossMailbox::new(),
            failure: Mutex::new(None),
            consumer_guard: Mutex::new(()),
            admission: None,
            maximum_duration: duration,
            maximum_ns,
        }
    }

    /// Once this source observes a denied admission, its PCM stays unavailable.
    pub fn with_admission(admission: AudioAdmission) -> Self {
        Self {
            admission: Some(admission),
            ..Self::default()
        }
    }

    pub fn is_accepting(&self) -> bool {
        if self.producer_state.load(Ordering::Acquire) & CLOSED != 0 {
            return false;
        }
        if self.admission.as_ref().is_some_and(|admit| !admit()) {
            // The admission check only latches closure. The owner drains and
            // retires the source through close(), outside the capture callback.
            self.producer_state.fetch_or(CLOSED, Ordering::AcqRel);
            return false;
        }
        true
    }

    /// Zero-allocation realtime producer entrypoint.
    pub fn offer(&self, samples: &[f32], sample_rate: f64, timestamp: f64) {
        if (self.admission.is_some() && !self.is_accepting())
            || !(8_000.0..=384_000.0).contains(&sample_rate)
            || !timestamp.is_finite()
            || samples.is_empty()
        {
            return;
        }
        let duration = (samples.len() as f64) / sample_rate;
        if !(timestamp + duration).is_finite() {
            self.fail_realtime(RealtimeCaptureFailure::InvalidTimestamp);
            return;
        }
        match self
            .producer_state
            .compare_exchange(0, WRITING, Ordering::Acquire, Ordering::Relaxed)
        {
            Ok(_) => {
                self.publish(samples, sample_rate, timestamp, duration);
                self.producer_state.fetch_and(!WRITING, Ordering::Release);
            }
            Err(WRITING) => self.fail_realtime(RealtimeCaptureFailure::ConcurrentCallbacks),
            Err(_) => {}
        }
    }

    fn publish(&self, samples: &[f32], sample_rate: f64, timestamp: f64, duration: f64) {
        let sequence = self.received_frames.fetch_add(1, Ordering::Relaxed) + 1;
        let peak = samples.iter().fold(0.0f32, |acc, &s| {
            acc.max(if s.is_finite() { s.abs() } else { 0.0 })
        });
        self.peak_bits.store(peak.to_bits(), Ordering::Relaxed);

        if duration > self.maximum_duration || samples.len() > PCM_RING_CAPACITY {
            self.losses.record(timestamp, duration);
            return;
        }

        let ns = (duration * 1_000_000_000.0).round() as u64;
        let fw = self.frame_write.load(Ordering::Relaxed);
        let fr = self.frame_read.load(Ordering::Acquire);
        let pw = self.pcm_write.load(Ordering::Relaxed);
        let pr = self.pcm_read.load(Ordering::Acquire);
        let queued_ns = self
            .published_ns
            .load(Ordering::Relaxed)
            .wrapping_sub(self.consumed_ns.load(Ordering::Acquire));
        let queued_samples = pw.wrapping_sub(pr) as usize;

        if fw.wrapping_sub(fr) >= MAX_RING_FRAMES as u64
            || queued_ns.saturating_add(ns) > self.maximum_ns
            || queued_samples + samples.len() > PCM_RING_CAPACITY
        {
            self.losses.record(timestamp, duration);
            return;
        }

        let start_idx = (pw as usize) % PCM_RING_CAPACITY;
        let first_part = (PCM_RING_CAPACITY - start_idx).min(samples.len());
        let second_part = samples.len() - first_part;
        // The occupancy checks above reserve these PCM ranges exclusively for this writer.
        unsafe {
            let ring = self.pcm_ring.as_ptr().cast::<f32>().cast_mut();
            std::ptr::copy_nonoverlapping(samples.as_ptr(), ring.add(start_idx), first_part);
            std::ptr::copy_nonoverlapping(samples.as_ptr().add(first_part), ring, second_part);
        }
        self.meta_slots[(fw as usize) % MAX_RING_FRAMES].set(FrameMeta {
            sample_start: start_idx,
            sample_count: samples.len(),
            sample_rate,
            timestamp,
            sequence,
            duration_ns: ns,
        });

        self.pcm_write
            .store(pw.wrapping_add(samples.len() as u64), Ordering::Release);
        self.published_ns.fetch_add(ns, Ordering::Release);
        self.frame_write
            .store(fw.wrapping_add(1), Ordering::Release);
    }

    pub fn drain(&self) -> Vec<CapturedAudio> {
        self.drain_batch().frames
    }

    pub fn drain_batch(&self) -> AudioIngressBatch {
        let mut batch = AudioIngressBatch::default();
        self.drain_batch_into(&mut batch);
        batch
    }

    pub fn drain_batch_into(&self, batch: &mut AudioIngressBatch) {
        let _guard = self.consumer_guard.lock();
        batch.losses.clear();
        if !self.is_accepting() {
            batch.frames.clear();
            return;
        }
        let end = self.frame_write.load(Ordering::Acquire);
        let mut read = self.frame_read.load(Ordering::Relaxed);
        let count = (end.wrapping_sub(read) as usize).min(MAX_RING_FRAMES);
        batch.frames.resize_with(count, CapturedAudio::default);
        let mut consumed_samples = 0u64;
        let mut consumed_ns = 0u64;

        for frame in &mut batch.frames {
            let meta = self.meta_slots[(read as usize) % MAX_RING_FRAMES].get();
            if frame.samples.capacity() > meta.sample_count.saturating_mul(2) {
                frame.samples = Vec::new();
            }
            frame.samples.resize(meta.sample_count, 0.0);
            let first_part = (PCM_RING_CAPACITY - meta.sample_start).min(meta.sample_count);
            let second_part = meta.sample_count - first_part;
            // The acquired write index makes the frame visible. It remains published
            // until the consumer advances the read indices below.
            unsafe {
                let ring = self.pcm_ring.as_ptr().cast::<f32>();
                std::ptr::copy_nonoverlapping(
                    ring.add(meta.sample_start),
                    frame.samples.as_mut_ptr(),
                    first_part,
                );
                std::ptr::copy_nonoverlapping(
                    ring,
                    frame.samples.as_mut_ptr().add(first_part),
                    second_part,
                );
            }
            consumed_samples = consumed_samples.wrapping_add(meta.sample_count as u64);
            consumed_ns = consumed_ns.wrapping_add(meta.duration_ns);
            read = read.wrapping_add(1);
            frame.sample_rate = meta.sample_rate;
            frame.timestamp = meta.timestamp;
            frame.sequence = meta.sequence;
        }

        if consumed_samples > 0 {
            self.pcm_read.fetch_add(consumed_samples, Ordering::Release);
            self.consumed_ns.fetch_add(consumed_ns, Ordering::Release);
            self.frame_read.store(read, Ordering::Release);
        }

        let loss = self.losses.consume();
        if self.is_accepting() {
            batch.losses.extend(loss);
        } else {
            batch.frames.clear();
        }
    }

    pub(crate) fn queued_seconds(&self) -> f64 {
        let consumed = self.consumed_ns.load(Ordering::Acquire);
        let published = self.published_ns.load(Ordering::Acquire);
        if self.is_accepting() {
            (published.wrapping_sub(consumed) as f64 / 1_000_000_000.0).min(self.maximum_duration)
        } else {
            0.0
        }
    }

    pub fn snapshot(&self) -> AudioIngressSnapshot {
        AudioIngressSnapshot {
            queued_seconds: self.queued_seconds(),
            dropped_seconds: self.losses.total_duration(),
            received_frames: self.received_frames.load(Ordering::Relaxed),
            peak: f32::from_bits(self.peak_bits.load(Ordering::Relaxed)),
            failure: RealtimeCaptureFailure::message(self.realtime_failure.load(Ordering::Relaxed))
                .map(str::to_owned)
                .or_else(|| self.failure.lock().clone()),
        }
    }

    pub fn fail_realtime(&self, reason: RealtimeCaptureFailure) {
        if self.is_accepting() {
            let _ = self.realtime_failure.compare_exchange(
                0,
                reason as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    pub fn fail(&self, message: &str) {
        if !self.is_accepting() {
            return;
        }
        let mut guard = self.failure.lock();
        if guard.is_none() {
            let truncated: String = message.chars().take(512).collect();
            *guard = Some(truncated);
        }
    }

    pub fn close(&self) {
        self.producer_state.fetch_or(CLOSED, Ordering::AcqRel);
        while self.producer_state.load(Ordering::Acquire) & WRITING != 0 {
            std::thread::yield_now();
        }
        let _guard = self.consumer_guard.lock();
        self.discard_all_locked();
    }

    fn discard_all_locked(&self) {
        let end = self.frame_write.load(Ordering::Acquire);
        let mut read = self.frame_read.load(Ordering::Relaxed);
        let mut samples = 0u64;
        let mut ns = 0u64;
        while read != end {
            let meta = self.meta_slots[(read as usize) % MAX_RING_FRAMES].get();
            samples = samples.wrapping_add(meta.sample_count as u64);
            ns = ns.wrapping_add(meta.duration_ns);
            read = read.wrapping_add(1);
        }
        if samples > 0 {
            self.pcm_read.fetch_add(samples, Ordering::Release);
            self.consumed_ns.fetch_add(ns, Ordering::Release);
            self.frame_read.store(read, Ordering::Release);
        }
    }
}

/// Mixdown helpers for native PCM buffers (non-allocating into caller scratch buffer).
pub fn mixdown_f32_planar(channels: &[&[f32]], out: &mut [f32]) {
    let ch_count = channels.len();
    if ch_count == 0 || out.is_empty() {
        return;
    }
    let scale = 1.0 / (ch_count as f32);
    out.fill(0.0);
    for ch in channels {
        let n = out.len().min(ch.len());
        for i in 0..n {
            let v = ch[i];
            if v.is_finite() {
                out[i] += v * scale;
            }
        }
    }
}

pub fn mixdown_f32_interleaved(interleaved: &[f32], channels: usize, out: &mut [f32]) {
    if channels == 0 || out.is_empty() {
        return;
    }
    let scale = 1.0 / (channels as f32);
    let frames = out.len().min(interleaved.len() / channels);
    for i in 0..frames {
        let mut acc = 0.0f32;
        for c in 0..channels {
            let v = interleaved[i * channels + c];
            if v.is_finite() {
                acc += v;
            }
        }
        out[i] = acc * scale;
    }
}

pub fn mixdown_i16_interleaved(interleaved: &[i16], channels: usize, out: &mut [f32]) {
    if channels == 0 || out.is_empty() {
        return;
    }
    let scale = 1.0 / (32_768.0 * channels as f32);
    let frames = out.len().min(interleaved.len() / channels);
    for i in 0..frames {
        let mut acc = 0.0f32;
        for c in 0..channels {
            acc += interleaved[i * channels + c] as f32;
        }
        out[i] = acc * scale;
    }
}

pub fn mixdown_i32_interleaved(interleaved: &[i32], channels: usize, out: &mut [f32]) {
    if channels == 0 || out.is_empty() {
        return;
    }
    let scale = 1.0 / (2_147_483_648.0 * channels as f32);
    let frames = out.len().min(interleaved.len() / channels);
    for i in 0..frames {
        let mut acc = 0.0f32;
        for c in 0..channels {
            acc += interleaved[i * channels + c] as f32;
        }
        out[i] = acc * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn revoked_admission_rejects_new_pcm_before_it_enters_the_ring() {
        let allowed = Arc::new(AtomicBool::new(true));
        let admission = Arc::clone(&allowed);
        let ingress =
            AudioIngress::with_admission(Arc::new(move || admission.load(Ordering::Acquire)));
        ingress.offer(&[0.5], 16_000.0, 1.0);
        assert_eq!(ingress.snapshot().received_frames, 1);

        allowed.store(false, Ordering::Release);
        ingress.offer(&[0.75], 16_000.0, 1.01);
        assert_eq!(ingress.snapshot().received_frames, 1);
        assert!(!ingress.is_accepting());
    }

    #[test]
    fn revoked_admission_withholds_queued_pcm_and_cannot_reopen() {
        let allowed = Arc::new(AtomicBool::new(true));
        let admission = Arc::clone(&allowed);
        let ingress =
            AudioIngress::with_admission(Arc::new(move || admission.load(Ordering::Acquire)));
        ingress.offer(&[0.5], 16_000.0, 1.0);
        assert!(ingress.snapshot().queued_seconds > 0.0);

        allowed.store(false, Ordering::Release);
        assert!(ingress.drain_batch().frames.is_empty());
        allowed.store(true, Ordering::Release);
        assert!(!ingress.is_accepting());
        assert!(ingress.drain_batch().frames.is_empty());
    }
}
