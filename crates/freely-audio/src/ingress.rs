//! Nonblocking handoff from native callbacks to one source pipeline.
//! Each source owns its ring and a separate mailbox for dropped audio.

mod loss;
mod mixdown;

use loss::{AudioLossMailbox, DrainBoundary};
pub use mixdown::{
    mixdown_f32_interleaved, mixdown_f32_planar, mixdown_i16_interleaved, mixdown_i32_interleaved,
};
use parking_lot::{Mutex, MutexGuard};
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use thiserror::Error;

/// Unread audio a source with a local decoder may hold. Both sources share one
/// model, so a final can wait for several decodes that take over a second each.
/// Slow decoding then delays words instead of cutting them. A longer queue would
/// let a model that never catches up fall too far behind the call.
/// A cloud source keeps the two seconds of [`AudioIngress::default`].
pub const LOCAL_QUEUE_SECONDS: f64 = 8.0;
/// Enough slots for the longest queue when a device delivers 256 frames at 48 kHz.
pub const MAX_RING_FRAMES: usize = 1536;
/// Preallocated circular PCM ring capacity (8 s @ 96 kHz, 2 s @ 384 kHz -> 3 MiB flat).
pub const PCM_RING_CAPACITY: usize = 768_000;
const WRITING: u8 = 1;
const CLOSED: u8 = 2;
pub(crate) const VALID_SAMPLE_RATES: std::ops::RangeInclusive<f64> = 8_000.0..=384_000.0;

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
    #[error("Permission denied. Enable audio capture in your privacy settings, then resume.")]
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

impl AudioCaptureError {
    pub(crate) fn invalid_timestamp() -> Self {
        Self::Configuration(
            "The source clock does not match the session timeline. Resume the source.".into(),
        )
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum RealtimeCaptureFailure {
    InvalidFormat = 1,
    InvalidTimestamp = 2,
    ConcurrentCallbacks = 3,
}

impl RealtimeCaptureFailure {
    // Allocate diagnostics on the consumer, never in a native callback.
    fn message(code: u8) -> Option<String> {
        match code {
            value if value == Self::InvalidFormat as u8 => {
                Some(AudioCaptureError::InvalidFormat.to_string())
            }
            value if value == Self::InvalidTimestamp as u8 => {
                Some(AudioCaptureError::invalid_timestamp().to_string())
            }
            value if value == Self::ConcurrentCallbacks as u8 => Some(
                "Multiple callbacks attempted to publish to one audio source. Resume the source."
                    .to_owned(),
            ),
            _ => None,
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

/// Preallocated ring with a single producer and a single consumer per source.
///
/// - The capture callback (`offer`) never locks or allocates.
/// - Fixed `MAX_RING_FRAMES` metadata slots + preallocated circular `f32` PCM buffer (`PCM_RING_CAPACITY`).
/// - At most `maximum_duration` seconds of audio. Overflow drops the newest frame and publishes its exact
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
            maximum_duration.clamp(0.02, LOCAL_QUEUE_SECONDS)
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
            losses: AudioLossMailbox::default(),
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
            || !VALID_SAMPLE_RATES.contains(&sample_rate)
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
        let sequence = self
            .received_frames
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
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
        if let Some(drain) = self.begin_drain() {
            drain.copy_into(batch);
        } else {
            batch.frames.clear();
            batch.losses.clear();
        }
    }

    fn begin_drain(&self) -> Option<Drain<'_>> {
        let guard = self.consumer_guard.lock();
        // A pending streaming Finalize follows this batch. A failed claim
        // must retry before returning, or it could look like an empty ring
        // and send Finalize ahead of audio. Only the consumer retries.
        let boundary = loop {
            if !self.is_accepting() {
                return None;
            }
            if let Some(boundary) = self.losses.take_boundary(&self.frame_write) {
                break boundary;
            }
            std::thread::yield_now();
        };
        Some(Drain {
            ingress: self,
            _guard: guard,
            boundary,
        })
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

    /// Stop admission and wait for the publisher to release the ring.
    /// Call this from the source owner outside the real-time callback.
    pub fn close(&self) {
        self.producer_state.fetch_or(CLOSED, Ordering::AcqRel);
        while self.producer_state.load(Ordering::Acquire) & WRITING != 0 {
            std::thread::yield_now();
        }
        let _guard = self.consumer_guard.lock();
        // CLOSED prevents future writes and the active callback has finished.
        // Discard unread slots in one step without walking ring metadata.
        self.pcm_read
            .store(self.pcm_write.load(Ordering::Acquire), Ordering::Release);
        self.consumed_ns
            .store(self.published_ns.load(Ordering::Acquire), Ordering::Release);
        self.frame_read
            .store(self.frame_write.load(Ordering::Acquire), Ordering::Release);
    }
}

/// Owns the selected ring slots until the consumer has copied their PCM.
struct Drain<'a> {
    ingress: &'a AudioIngress,
    _guard: MutexGuard<'a, ()>,
    boundary: DrainBoundary,
}

impl Drain<'_> {
    fn copy_into(self, batch: &mut AudioIngressBatch) {
        let ingress = self.ingress;
        batch.losses.clear();
        let mut read = ingress.frame_read.load(Ordering::Relaxed);
        let count = (self.boundary.frame_end.wrapping_sub(read) as usize).min(MAX_RING_FRAMES);
        batch.frames.resize_with(count, CapturedAudio::default);
        let mut consumed_samples = 0u64;
        let mut consumed_ns = 0u64;

        for frame in &mut batch.frames {
            let meta = ingress.meta_slots[(read as usize) % MAX_RING_FRAMES].get();
            if frame.samples.capacity() > meta.sample_count.saturating_mul(2) {
                frame.samples = Vec::new();
            }
            frame.samples.resize(meta.sample_count, 0.0);
            let first_part = (PCM_RING_CAPACITY - meta.sample_start).min(meta.sample_count);
            let second_part = meta.sample_count - first_part;
            // The acquired write index makes the frame visible. It remains published
            // until the consumer advances the read indices below.
            unsafe {
                let ring = ingress.pcm_ring.as_ptr().cast::<f32>();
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
            ingress
                .pcm_read
                .fetch_add(consumed_samples, Ordering::Release);
            ingress
                .consumed_ns
                .fetch_add(consumed_ns, Ordering::Release);
            ingress.frame_read.store(read, Ordering::Release);
        }

        if ingress.is_accepting() {
            batch.losses.extend(self.boundary.loss);
        } else {
            batch.frames.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn loss_after_a_retained_endpoint_cannot_overtake_it_during_a_drain() {
        use crate::SpeechWindow;

        let ingress = AudioIngress::default();
        let offer = |index: usize| {
            let value = if (155..200).contains(&index) {
                0.0
            } else {
                0.1
            };
            ingress.offer(&[value; 160], 16_000.0, index as f64 / 100.0);
        };
        for index in 0..199 {
            offer(index);
        }

        // Pause after selecting the batch, before releasing any of its slots.
        // A callback still fits 10 ms of silence, then drops the next frame.
        let drain = ingress.begin_drain().unwrap();
        offer(199);
        offer(200);
        let mut batch = AudioIngressBatch::default();
        drain.copy_into(&mut batch);
        assert_eq!(batch.frames.len(), 199);
        assert!(
            batch.losses.is_empty(),
            "premature loss: {:?}",
            batch.losses
        );
        let mut window = SpeechWindow::system_default();
        for frame in &batch.frames {
            window.append(&frame.samples, frame.timestamp);
        }
        assert!(window.can_decode());
        assert!(!window.should_finalize());

        offer(201);
        ingress.drain_batch_into(&mut batch);
        let [endpoint, resumed] = batch.frames.as_slice() else {
            panic!("expected the retained endpoint and resumed capture");
        };
        assert_eq!((endpoint.sequence, resumed.sequence), (200, 202));
        window.append(&endpoint.samples, endpoint.timestamp);
        assert!(window.should_finalize());
        let [loss] = batch.losses.as_slice() else {
            panic!("expected exactly one loss");
        };
        assert!((endpoint.timestamp + endpoint.duration() - loss.start_time).abs() < 1e-8);
        assert!((loss.end_time - resumed.timestamp).abs() < 1e-8);
        assert!((loss.duration - 0.01).abs() < 1e-8);

        ingress.drain_batch_into(&mut batch);
        assert!(batch.frames.is_empty());
        assert!(batch.losses.is_empty());
        assert_eq!(ingress.snapshot().received_frames, 202);
        assert_eq!(ingress.snapshot().queued_seconds, 0.0);
    }

    #[test]
    fn revoking_admission_while_copying_discards_the_whole_selected_batch() {
        let allowed = Arc::new(AtomicBool::new(true));
        let admission = Arc::clone(&allowed);
        let ingress =
            AudioIngress::with_admission(Arc::new(move || admission.load(Ordering::Acquire)));
        ingress.offer(&vec![0.1; 32_000], 16_000.0, 0.0);
        ingress.offer(&[0.1; 160], 16_000.0, 2.0);
        let drain = ingress.begin_drain().unwrap();
        assert_eq!(drain.boundary.frame_end, 1);
        assert!(drain.boundary.loss.is_some());

        allowed.store(false, Ordering::Release);
        let mut batch = AudioIngressBatch::default();
        drain.copy_into(&mut batch);
        assert!(batch.frames.is_empty());
        assert!(batch.losses.is_empty());
        ingress.close();

        // Restarting uses a fresh source. A recycled batch must contain
        // neither stale losses nor samples from the retired epoch.
        allowed.store(true, Ordering::Release);
        assert!(!ingress.is_accepting());
        let restarted = AudioIngress::default();
        restarted.offer(&[0.5; 160], 16_000.0, 2.01);
        restarted.drain_batch_into(&mut batch);
        assert_eq!(batch.frames.len(), 1);
        assert_eq!(batch.frames[0].sequence, 1);
        assert_eq!(batch.frames[0].samples, [0.5; 160]);
        assert!(batch.losses.is_empty());
    }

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
