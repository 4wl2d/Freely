//! The HAL calls this code on a real-time thread. Configure the clock,
//! validate the stream format and preallocate mono scratch before Start.
//! The callback must never block or allocate on the audio thread.

use super::require_open_ingress;
use crate::audio_properties::global_property;
use crate::raw_uptime_ns;
use freely_audio::{
    monotonic_uptime_seconds, AudioCaptureError, AudioIngress, RealtimeCaptureFailure,
};
use objc2_core_audio::{
    AudioConvertHostTimeToNanos, AudioGetCurrentHostTime, AudioGetHostClockFrequency,
    AudioObjectGetPropertyData, AudioObjectID,
};
use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
    kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatFlagsNativeEndian,
    kAudioFormatLinearPCM, AudioBuffer, AudioBufferList, AudioStreamBasicDescription,
    AudioTimeStamp, AudioTimeStampFlags,
};
use parking_lot::Mutex;
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
const MAX_CALLBACK_FRAMES: usize = 32_768;

#[derive(Clone, Copy, Debug, PartialEq)]
enum SampleEncoding {
    Float32,
    Signed16,
    Signed32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PcmFormat {
    sample_rate: f64,
    encoding: SampleEncoding,
}

pub(super) fn read_format(
    object: AudioObjectID,
    selector: u32,
) -> Result<PcmFormat, AudioCaptureError> {
    let mut format = MaybeUninit::<AudioStreamBasicDescription>::uninit();
    let mut size = size_of::<AudioStreamBasicDescription>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&global_property(selector)),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut format).cast(),
        )
    };
    if status != 0 || size as usize != size_of::<AudioStreamBasicDescription>() {
        return Err(AudioCaptureError::InvalidFormat);
    }
    validate_format(unsafe { format.assume_init() })
}

fn validate_format(format: AudioStreamBasicDescription) -> Result<PcmFormat, AudioCaptureError> {
    let flags = format.mFormatFlags;
    let is_float = flags & kAudioFormatFlagIsFloat != 0;
    let is_signed = flags & kAudioFormatFlagIsSignedInteger != 0;
    let encoding = match (is_float, is_signed, format.mBitsPerChannel) {
        (true, false, 32) => SampleEncoding::Float32,
        (false, true, 16) => SampleEncoding::Signed16,
        (false, true, 32) => SampleEncoding::Signed32,
        _ => return Err(AudioCaptureError::InvalidFormat),
    };
    let sample_bytes = format.mBitsPerChannel / 8;
    let bytes_per_frame = if flags & kAudioFormatFlagIsNonInterleaved != 0 {
        Some(sample_bytes)
    } else {
        format.mChannelsPerFrame.checked_mul(sample_bytes)
    };
    if format.mFormatID != kAudioFormatLinearPCM
        || flags & kAudioFormatFlagIsPacked == 0
        || flags & kAudioFormatFlagIsBigEndian != kAudioFormatFlagsNativeEndian
        || !(1..=8).contains(&format.mChannelsPerFrame)
        || bytes_per_frame != Some(format.mBytesPerFrame)
        || format.mFramesPerPacket != 1
        || format.mBytesPerFrame != format.mBytesPerPacket
        || !(8_000.0..=384_000.0).contains(&format.mSampleRate)
    {
        return Err(AudioCaptureError::InvalidFormat);
    }
    Ok(PcmFormat {
        sample_rate: format.mSampleRate,
        encoding,
    })
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QaAudioClockAnchor {
    pub host_before_ns: u64,
    pub core_audio_ns: u64,
    pub host_after_ns: u64,
}

impl QaAudioClockAnchor {
    pub fn sample() -> Result<Self, AudioCaptureError> {
        for _ in 0..8 {
            let Some(host_before_ns) = raw_uptime_ns() else {
                break;
            };
            let core_audio_ns = unsafe { AudioConvertHostTimeToNanos(AudioGetCurrentHostTime()) };
            let Some(host_after_ns) = raw_uptime_ns() else {
                break;
            };
            if host_before_ns != 0
                && (host_before_ns..=host_after_ns).contains(&core_audio_ns)
                && host_after_ns - host_before_ns <= 100_000
            {
                return Ok(Self {
                    host_before_ns,
                    core_audio_ns,
                    host_after_ns,
                });
            }
        }
        Err(AudioCaptureError::Configuration(
            "Core Audio host time could not be bracketed on macOS uptime raw.".into(),
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) enum HostClock {
    Session {
        ticks: u64,
        uptime: f64,
        seconds_per_tick: f64,
    },
    Qa(QaAudioClockAnchor),
}

impl HostClock {
    fn new() -> Result<Self, AudioCaptureError> {
        let frequency = unsafe { AudioGetHostClockFrequency() };
        if !frequency.is_finite() || frequency <= 0.0 {
            return Err(AudioCaptureError::Configuration(
                "Core Audio's host clock is unavailable. Resume the source.".into(),
            ));
        }
        Ok(Self::Session {
            ticks: unsafe { AudioGetCurrentHostTime() },
            uptime: monotonic_uptime_seconds(),
            seconds_per_tick: frequency.recip(),
        })
    }

    fn timestamp(&self, time: &AudioTimeStamp) -> Option<f64> {
        if !time.mFlags.contains(AudioTimeStampFlags::HostTimeValid) || time.mHostTime == 0 {
            return None;
        }
        match *self {
            Self::Session {
                ticks,
                uptime,
                seconds_per_tick,
            } => {
                let tick_delta = i128::from(time.mHostTime) - i128::from(ticks);
                Some(uptime + tick_delta as f64 * seconds_per_tick)
            }
            Self::Qa(anchor) => {
                let host_ns = unsafe { AudioConvertHostTimeToNanos(time.mHostTime) };
                // Store a small offset so all integer nanoseconds survive the ingress f64.
                let elapsed_ns = host_ns.checked_sub(anchor.core_audio_ns)?;
                Some(elapsed_ns as f64 / 1_000_000_000.0)
            }
        }
    }
}

pub(super) struct IoProcContext {
    ingress: Arc<AudioIngress>,
    format: PcmFormat,
    scratch_mono: Mutex<Box<[f32]>>,
    clock: HostClock,
    active: AtomicBool,
}

impl IoProcContext {
    pub(super) fn new(
        ingress: Arc<AudioIngress>,
        format: PcmFormat,
        clock: Option<HostClock>,
    ) -> Result<Self, AudioCaptureError> {
        Ok(Self {
            ingress,
            format,
            scratch_mono: Mutex::new(vec![0.0; MAX_CALLBACK_FRAMES].into_boxed_slice()),
            clock: match clock {
                Some(clock) => clock,
                None => HostClock::new()?,
            },
            active: AtomicBool::new(true),
        })
    }

    pub(super) fn is_qa(&self) -> bool {
        matches!(self.clock, HostClock::Qa(_))
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub(super) fn close(&self) {
        self.deactivate();
        self.ingress.close();
    }

    pub(super) fn drain_qa(&self) -> freely_audio::AudioIngressBatch {
        let _settled = self.scratch_mono.lock();
        self.ingress.drain_batch()
    }

    pub(super) fn check_start(&self) -> Result<(), AudioCaptureError> {
        require_open_ingress(&self.ingress)?;
        if !self.is_active() {
            return Err(AudioCaptureError::Configuration(
                "The selected audio source changed while starting. Select it again to resume."
                    .into(),
            ));
        }
        Ok(())
    }

    pub(super) fn fail(&self, message: &'static str) {
        self.deactivate();
        self.ingress.fail(message);
    }

    fn fail_realtime(&self, reason: RealtimeCaptureFailure) {
        self.deactivate();
        self.ingress.fail_realtime(reason);
    }

    // SAFETY: The HAL supplies a live variable-length AudioBufferList and AudioTimeStamp
    // for this callback. PCM layout was checked before the device began delivering buffers.
    pub(super) unsafe fn receive(
        &self,
        input: NonNull<AudioBufferList>,
        time: NonNull<AudioTimeStamp>,
    ) {
        if !self.is_active() || !self.ingress.is_accepting() {
            return;
        }
        let input = input.as_ptr();
        let buffer_count = unsafe { (*input).mNumberBuffers } as usize;
        let first_buffer = unsafe {
            input
                .cast::<u8>()
                .add(offset_of!(AudioBufferList, mBuffers))
                .cast::<AudioBuffer>()
        };
        let buffers = unsafe { std::slice::from_raw_parts(first_buffer, buffer_count) };
        let qa = self.is_qa();
        if qa
            && (buffers.is_empty()
                || buffers
                    .iter()
                    .any(|buffer| buffer.mData.is_null() || buffer.mDataByteSize == 0))
        {
            self.fail_realtime(RealtimeCaptureFailure::InvalidFormat);
            return;
        }
        if buffers
            .iter()
            .all(|buffer| buffer.mData.is_null() || buffer.mDataByteSize == 0)
        {
            return;
        }

        let Some(timestamp) = self.clock.timestamp(unsafe { time.as_ref() }) else {
            self.fail_realtime(RealtimeCaptureFailure::InvalidTimestamp);
            return;
        };
        let Some(mut scratch) = self.scratch_mono.try_lock() else {
            self.fail_realtime(RealtimeCaptureFailure::ConcurrentCallbacks);
            return;
        };
        let frame_count = unsafe {
            match self.format.encoding {
                SampleEncoding::Float32 => {
                    mix_buffers(buffers, &mut scratch, qa, |value: f32| value)
                }
                SampleEncoding::Signed16 => mix_buffers(buffers, &mut scratch, qa, |value: i16| {
                    f32::from(value) / 32_768.0
                }),
                SampleEncoding::Signed32 => mix_buffers(buffers, &mut scratch, qa, |value: i32| {
                    value as f32 / 2_147_483_648.0
                }),
            }
        };
        let Some(frame_count) = frame_count else {
            self.fail_realtime(RealtimeCaptureFailure::InvalidFormat);
            return;
        };
        if self.is_active() {
            self.ingress
                .offer(&scratch[..frame_count], self.format.sample_rate, timestamp);
        }
    }
}

/// Mixes planar or interleaved packed PCM input into preallocated mono scratch.
/// Core Audio supplies null data pointers for disabled streams.
unsafe fn mix_buffers<T: Copy>(
    buffers: &[AudioBuffer],
    output: &mut [f32],
    reject_nonfinite: bool,
    normalize: impl Fn(T) -> f32,
) -> Option<usize> {
    let active = || buffers.iter().filter(|buffer| !buffer.mData.is_null());
    let mut frame_count = None;
    let mut total_channels = 0usize;
    for buffer in active() {
        let channels = buffer.mNumberChannels as usize;
        let bytes_per_frame = channels.checked_mul(size_of::<T>())?;
        let byte_size = buffer.mDataByteSize as usize;
        if bytes_per_frame == 0
            || !buffer.mData.cast::<T>().is_aligned()
            || !byte_size.is_multiple_of(bytes_per_frame)
        {
            return None;
        }
        let frames = byte_size / bytes_per_frame;
        if frames == 0 || frames > output.len() || frame_count.is_some_and(|count| count != frames)
        {
            return None;
        }
        frame_count = Some(frames);
        total_channels = total_channels.checked_add(channels)?;
    }
    let frame_count = frame_count?;
    let output = &mut output[..frame_count];
    output.fill(0.0);
    let scale = 1.0 / total_channels as f32;
    for buffer in active() {
        let channels = buffer.mNumberChannels as usize;
        let samples =
            unsafe { std::slice::from_raw_parts(buffer.mData.cast::<T>(), frame_count * channels) };
        for (output, frame) in output.iter_mut().zip(samples.chunks_exact(channels)) {
            for &sample in frame {
                let value = normalize(sample);
                if value.is_finite() {
                    *output += value * scale;
                } else if reject_nonfinite {
                    return None;
                }
            }
        }
    }
    Some(frame_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_grant_revoked_during_setup_cannot_start_even_if_reauthorized_later() {
        let approved = Arc::new(AtomicBool::new(true));
        let grant = approved.clone();
        let context = IoProcContext {
            ingress: Arc::new(AudioIngress::with_admission(Arc::new(move || {
                grant.load(Ordering::Acquire)
            }))),
            format: PcmFormat {
                sample_rate: 48_000.0,
                encoding: SampleEncoding::Float32,
            },
            scratch_mono: Mutex::new(Box::default()),
            clock: HostClock::new().unwrap(),
            active: AtomicBool::new(true),
        };
        assert!(context.check_start().is_ok());
        approved.store(false, Ordering::Release);
        assert!(context.check_start().is_err());
        approved.store(true, Ordering::Release);
        assert!(context.check_start().is_err());
    }

    #[test]
    fn native_format_validates_pcm_before_interpreting_the_callback() {
        let mut format = AudioStreamBasicDescription {
            mSampleRate: 44_100.0,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagsNativeEndian
                | kAudioFormatFlagIsFloat
                | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let float = PcmFormat {
            sample_rate: 44_100.0,
            encoding: SampleEncoding::Float32,
        };
        assert_eq!(validate_format(format), Ok(float));
        format.mFormatFlags |= kAudioFormatFlagIsNonInterleaved;
        assert_eq!(
            validate_format(format),
            Err(AudioCaptureError::InvalidFormat)
        );
        format.mBytesPerPacket = 4;
        format.mBytesPerFrame = 4;
        assert_eq!(validate_format(format), Ok(float));
        format.mFormatFlags &= !kAudioFormatFlagIsFloat;
        format.mFormatFlags |= kAudioFormatFlagIsSignedInteger;
        assert_eq!(
            validate_format(format),
            Ok(PcmFormat {
                encoding: SampleEncoding::Signed32,
                ..float
            })
        );
        format.mBitsPerChannel = 16;
        format.mBytesPerFrame = 2;
        format.mBytesPerPacket = 2;
        assert_eq!(
            validate_format(format),
            Ok(PcmFormat {
                encoding: SampleEncoding::Signed16,
                ..float
            })
        );
        format.mFormatFlags = 0;
        assert_eq!(
            validate_format(format),
            Err(AudioCaptureError::InvalidFormat)
        );
    }

    #[test]
    fn native_mixdown_checks_buffer_boundaries_and_ignores_disabled_streams() {
        let mut stereo = [1.0f32, -1.0, 0.5, f32::NAN];
        let mut mono = [0.5f32, 1.0];
        let mut output = [0.0f32; 2];
        let mut buffers = [
            AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: 16,
                mData: stereo.as_mut_ptr().cast(),
            },
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 8,
                mData: mono.as_mut_ptr().cast(),
            },
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 8,
                mData: std::ptr::null_mut(),
            },
        ];
        let float = |value: f32| value;
        assert_eq!(
            unsafe { mix_buffers(&buffers, &mut output, false, float) },
            Some(2)
        );
        assert!((output[0] - 1.0 / 6.0).abs() < 1e-6);
        assert!((output[1] - 0.5).abs() < 1e-6);
        buffers[1].mDataByteSize = 4;
        assert_eq!(
            unsafe { mix_buffers(&buffers, &mut output, false, float) },
            None
        );
    }

    #[test]
    fn malformed_float_samples_fail_only_the_qa_mix() {
        let mut samples = [0.5f32, f32::NAN];
        let buffers = [AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: 8,
            mData: samples.as_mut_ptr().cast(),
        }];
        let mut output = [0.0; 2];
        assert_eq!(
            unsafe { mix_buffers(&buffers, &mut output, false, |sample: f32| sample) },
            Some(2)
        );
        assert_eq!(output, [0.5, 0.0]);
        assert_eq!(
            unsafe { mix_buffers(&buffers, &mut output, true, |sample: f32| sample) },
            None
        );
    }

    #[test]
    fn native_host_clock_uses_the_first_sample_timestamp() {
        let clock = HostClock::Session {
            ticks: 10,
            uptime: 1_000.0,
            seconds_per_tick: 0.01,
        };
        let mut time = AudioTimeStamp {
            mHostTime: 8,
            mFlags: AudioTimeStampFlags::HostTimeValid,
            ..unsafe { std::mem::zeroed() }
        };
        assert!((clock.timestamp(&time).unwrap() - 999.98).abs() < 1e-9);
        time.mFlags = AudioTimeStampFlags::empty();
        assert_eq!(clock.timestamp(&time), None);
    }

    #[test]
    fn native_callback_publishes_on_device_time_and_fences_a_failed_source() {
        let ingress = Arc::new(AudioIngress::default());
        let context = IoProcContext {
            ingress: Arc::clone(&ingress),
            format: PcmFormat {
                sample_rate: 48_000.0,
                encoding: SampleEncoding::Signed16,
            },
            scratch_mono: Mutex::new(vec![0.0; 2].into_boxed_slice()),
            clock: HostClock::Session {
                ticks: 1_000,
                uptime: 1_500.0,
                seconds_per_tick: 0.01,
            },
            active: AtomicBool::new(true),
        };
        let mut samples = [16_384i16, -16_384];
        let input = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 4,
                mData: samples.as_mut_ptr().cast(),
            }],
        };
        let time = AudioTimeStamp {
            mHostTime: 990,
            mFlags: AudioTimeStampFlags::HostTimeValid,
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { context.receive(NonNull::from(&input), NonNull::from(&time)) };
        samples.fill(0);
        let frames = ingress.drain();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].samples, [0.5, -0.5]);
        assert_eq!(frames[0].sample_rate, 48_000.0);
        assert!((frames[0].timestamp - 1_499.9).abs() < 1e-9);

        context.fail("The selected audio source stopped.");
        unsafe { context.receive(NonNull::from(&input), NonNull::from(&time)) };
        let state = ingress.snapshot();
        assert_eq!(state.received_frames, 1);
        assert_eq!(
            state.failure.as_deref(),
            Some("The selected audio source stopped.")
        );
        assert!(ingress.drain().is_empty());
    }
}
