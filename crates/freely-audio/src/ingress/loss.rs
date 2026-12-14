//! Pair a loss notice with the frame cursor it belongs to. A producer can
//! accept more PCM and then drop newer frames while a drain copies old PCM.
//! Reading the live mailbox after that copy would deliver the loss too early.

use super::CapturedAudioLoss;
use std::sync::atomic::{AtomicU64, Ordering};

const EMPTY: u64 = 0;
const WRITING: u64 = 1;

#[derive(Default)]
pub(super) struct AudioLossMailbox {
    // Zero is empty. Positive even versions identify published envelopes.
    // an odd version means the sole producer is editing the envelope.
    version: AtomicU64,
    first_bits: AtomicU64,
    last_bits: AtomicU64,
    pending_bits: AtomicU64,
    total_bits: AtomicU64,
}

pub(super) struct DrainBoundary {
    pub frame_end: u64,
    pub loss: Option<CapturedAudioLoss>,
}

impl AudioLossMailbox {
    pub(super) fn total_duration(&self) -> f64 {
        f64::from_bits(self.total_bits.load(Ordering::SeqCst))
    }

    pub(super) fn record(&self, timestamp: f64, duration: f64) {
        // Entering the write and observing a consumer's acknowledgment must
        // be one operation. A new envelope cannot inherit a consumed start.
        let version = self.version.fetch_or(WRITING, Ordering::SeqCst);
        let (first, last, pending) = if version == EMPTY {
            (timestamp, timestamp + duration, duration)
        } else {
            let first = f64::from_bits(self.first_bits.load(Ordering::SeqCst));
            let last = f64::from_bits(self.last_bits.load(Ordering::SeqCst));
            let pending = f64::from_bits(self.pending_bits.load(Ordering::SeqCst));
            (
                timestamp.min(first),
                (timestamp + duration).max(last),
                pending + duration,
            )
        };
        self.first_bits.store(first.to_bits(), Ordering::SeqCst);
        self.last_bits.store(last.to_bits(), Ordering::SeqCst);
        self.pending_bits.store(pending.to_bits(), Ordering::SeqCst);
        let total = self.total_duration() + duration;
        self.total_bits.store(total.to_bits(), Ordering::SeqCst);
        self.version
            .store(version.wrapping_add(2).max(2), Ordering::SeqCst);
    }

    /// Called under the consumer lock. If a drop straddles the frame cursor
    /// read, leave both PCM and the notice untouched for the consumer to retry.
    pub(super) fn take_boundary(&self, frame_write: &AtomicU64) -> Option<DrainBoundary> {
        let version = self.version.load(Ordering::SeqCst);
        let frame_end = frame_write.load(Ordering::Acquire);
        self.claim(version, frame_end)
    }

    fn claim(&self, version: u64, frame_end: u64) -> Option<DrainBoundary> {
        if version == EMPTY {
            return (self.version.load(Ordering::SeqCst) == EMPTY).then_some(DrainBoundary {
                frame_end,
                loss: None,
            });
        }
        if version & WRITING != 0 {
            return None;
        }
        let loss = CapturedAudioLoss {
            start_time: f64::from_bits(self.first_bits.load(Ordering::SeqCst)),
            end_time: f64::from_bits(self.last_bits.load(Ordering::SeqCst)),
            duration: f64::from_bits(self.pending_bits.load(Ordering::SeqCst)),
        };
        // Only the serialized consumer can return the version to EMPTY.
        // A producer publishing any further loss invalidates this claim.
        self.version
            .compare_exchange(version, EMPTY, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        Some(DrainBoundary {
            frame_end,
            loss: Some(loss),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_during_cursor_selection_defers_the_entire_snapshot() {
        let mailbox = AudioLossMailbox::default();
        let stale_empty = mailbox.version.load(Ordering::SeqCst);
        mailbox.record(1.0, 0.25);
        assert!(mailbox.claim(stale_empty, 1).is_none());

        let stale_pending = mailbox.version.load(Ordering::SeqCst);
        mailbox.record(1.5, 0.25);
        assert!(mailbox.claim(stale_pending, 2).is_none());
        let frames = AtomicU64::new(3);
        let boundary = mailbox.take_boundary(&frames).unwrap();
        assert_eq!(boundary.frame_end, 3);
        assert_eq!(
            boundary.loss,
            Some(CapturedAudioLoss {
                start_time: 1.0,
                end_time: 1.75,
                duration: 0.5,
            })
        );
        assert!(mailbox.take_boundary(&frames).unwrap().loss.is_none());

        mailbox.record(3.0, 0.125);
        let next = mailbox.take_boundary(&frames).unwrap().loss.unwrap();
        assert_eq!(next.start_time, 3.0);
        assert_eq!(next.duration, 0.125);
        assert_eq!(mailbox.total_duration(), 0.625);
    }
}
