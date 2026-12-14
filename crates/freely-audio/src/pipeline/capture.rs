//! Merge retained PCM and loss notices in capture order before dispatch.
//! A dropped newest frame often shares a batch with the *end* of an older
//! utterance. Resetting the decoder at the beginning of that batch would lose it.

use super::SourcePipeline;
use crate::ingress::{AudioCaptureError, AudioIngressBatch, CapturedAudio};
use freely_core::{AudioDiscontinuity, DiscontinuityCause};

const CLOCK_JITTER_SECONDS: f64 = 0.08;

pub(super) enum CaptureStep<'a> {
    Audio(&'a mut CapturedAudio),
    Break {
        // The transport resets at the first missing sample. The UI separately
        // receives a measured loss envelope, once, even across several breaks.
        reset: AudioDiscontinuity,
        report: Option<AudioDiscontinuity>,
    },
}

struct FrameEnd {
    sequence: u64,
    time: f64,
    sample_rate: f64,
}

#[derive(Default)]
pub(super) struct CaptureTimeline {
    previous: Option<FrameEnd>,
    reported_loss_end: Option<f64>,
    reset_since_frame: bool,
}

impl CaptureTimeline {
    /// A trailing drop already accounts for time beyond the last retained frame.
    pub(super) fn accounted_until(&self) -> Option<f64> {
        self.reported_loss_end
            .or_else(|| self.previous.as_ref().map(|frame| frame.time))
    }

    /// Drain into reusable storage. A frame can cause a break followed by the
    /// frame itself. Keep a reference for that next step instead of copying PCM.
    pub(super) fn drain<'a>(
        &'a mut self,
        source: &'a SourcePipeline,
        batch: &'a mut AudioIngressBatch,
    ) -> impl Iterator<Item = Result<CaptureStep<'a>, AudioCaptureError>> + 'a {
        source.ingress.drain_batch_into(batch);
        source.inner.lock().metrics.retained_batch_seconds =
            batch.frames.iter().map(CapturedAudio::duration).sum();

        let mut frames = batch.frames.iter_mut().peekable();
        let mut losses = batch.losses.drain(..).peekable();
        let mut pending = None;
        std::iter::from_fn(move || {
            if let Some(step) = pending.take() {
                return Some(Ok(step));
            }
            if let Some(loss) = losses.next_if(|loss| {
                frames
                    .peek()
                    .is_none_or(|frame| loss.start_time <= frame.timestamp)
            }) {
                let start = loss.start_time - source.session_origin;
                let end = loss.end_time - source.session_origin;
                let previous_end = self.accounted_until();
                self.reported_loss_end = Some(self.reported_loss_end.unwrap_or(end).max(end));
                self.reset_since_frame = true;
                let cause = DiscontinuityCause::Overflow;
                let overflow = CaptureStep::Break {
                    reset: source.gap(start, start, cause, None),
                    report: Some(source.gap(start, end, cause, Some(loss.duration))),
                };
                // A device can skip time before the first rejected frame.
                // Account for that interval without charging it to overflow.
                if let Some(previous) =
                    previous_end.filter(|time| start - time > CLOCK_JITTER_SECONDS)
                {
                    pending = Some(overflow);
                    let gap = source.gap(previous, start, DiscontinuityCause::DeviceChanged, None);
                    return Some(Ok(CaptureStep::Break {
                        reset: gap.clone(),
                        report: Some(gap),
                    }));
                }
                return Some(Ok(overflow));
            }

            let frame = frames.next()?;
            frame.timestamp -= source.session_origin;
            if !(-1.0..=source.elapsed() + 1.0).contains(&frame.timestamp) {
                return Some(Err(AudioCaptureError::invalid_timestamp()));
            }
            if let Some((boundary, cause)) = self.gap_before(frame) {
                let reset = source.gap(
                    boundary.min(frame.timestamp),
                    boundary.max(frame.timestamp),
                    cause,
                    None,
                );
                pending = Some(CaptureStep::Audio(frame));
                return Some(Ok(CaptureStep::Break {
                    report: (cause != DiscontinuityCause::Overflow).then(|| reset.clone()),
                    reset,
                }));
            }
            Some(Ok(CaptureStep::Audio(frame)))
        })
    }

    fn gap_before(&mut self, frame: &CapturedAudio) -> Option<(f64, DiscontinuityCause)> {
        let end_time = frame.timestamp + frame.duration();
        let previous = self.previous.replace(FrameEnd {
            sequence: frame.sequence,
            time: end_time,
            sample_rate: frame.sample_rate,
        });
        let reported_loss_end = self.reported_loss_end.take();
        let already_reset = std::mem::take(&mut self.reset_since_frame);
        // The mailbox can combine noncontiguous drops. Keep an envelope alive
        // while it still contains later missing frames, including across drains.
        if reported_loss_end.is_some_and(|end| end > end_time) {
            self.reported_loss_end = reported_loss_end;
        }
        let previous = previous?;
        let after_reported_loss = reported_loss_end.is_some_and(|end| end > previous.time);
        let boundary = reported_loss_end.map_or(previous.time, |end| {
            previous.time.max(end.min(frame.timestamp))
        });
        let format_changed = (previous.sample_rate - frame.sample_rate).abs() > 1e-6;
        let missing_sequence = previous.sequence.wrapping_add(1) != frame.sequence;
        if format_changed
            || (missing_sequence && !after_reported_loss)
            || (frame.timestamp - boundary).abs() > CLOCK_JITTER_SECONDS
        {
            Some((boundary, DiscontinuityCause::DeviceChanged))
        } else if missing_sequence && !already_reset {
            Some((previous.time, DiscontinuityCause::Overflow))
        } else {
            None
        }
    }
}

impl SourcePipeline {
    pub(super) fn record_frame(&self, frame: &CapturedAudio) {
        let mut inner = self.inner.lock();
        inner.metrics.sample_rate = frame.sample_rate;
        inner.metrics.last_audio_at = Some(self.elapsed());
    }

    pub(super) fn release_retained_audio(&self, duration: f64) {
        let mut inner = self.inner.lock();
        inner.metrics.retained_batch_seconds =
            (inner.metrics.retained_batch_seconds - duration).max(0.0);
    }
}
