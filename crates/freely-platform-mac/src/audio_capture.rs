use crate::audio_tap::{
    global_property, read_object_ids, AudioTapError, CaptureScope, CoreAudioProcessTap,
    QaAudioPlayer, PERMISSION_ERROR,
};
use block2::RcBlock;
use freely_audio::{
    monotonic_uptime_seconds, AudioCaptureError, AudioIngress, RealtimeCaptureFailure,
};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyScopeInput,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyProcessObjectList,
    kAudioObjectPropertyName, kAudioObjectSystemObject, kAudioStreamPropertyVirtualFormat,
    kAudioSubTapUIDKey, kAudioTapPropertyFormat, AudioConvertHostTimeToNanos,
    AudioDeviceCreateIOProcIDWithBlock, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID,
    AudioDeviceStart, AudioDeviceStop, AudioGetCurrentHostTime, AudioGetHostClockFrequency,
    AudioHardwareCreateAggregateDevice, AudioHardwareDestroyAggregateDevice,
    AudioObjectAddPropertyListenerBlock, AudioObjectGetPropertyData, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectRemovePropertyListenerBlock,
};
use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
    kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatFlagsNativeEndian,
    kAudioFormatLinearPCM, AudioBuffer, AudioBufferList, AudioStreamBasicDescription,
    AudioTimeStamp, AudioTimeStampFlags,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use parking_lot::Mutex;
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use uuid::Uuid;

const PRIVATE_TAP_DEVICE_PREFIX: &str = "local.freely.tap-agg.";
const MAX_CALLBACK_FRAMES: usize = 32_768;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct MicrophoneDevice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct AudioApplication {
    pub pid: i32,
    pub bundle_id: String,
    pub name: String,
}

pub fn list_audio_applications() -> Vec<AudioApplication> {
    autoreleasepool(|_| {
        let own_pid = std::process::id() as i32;
        let mut apps: Vec<_> = NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter_map(|app| {
                let pid = app.processIdentifier();
                if pid <= 0
                    || pid == own_pid
                    || app.isTerminated()
                    || app.activationPolicy() != NSApplicationActivationPolicy::Regular
                {
                    return None;
                }
                let bundle_id = app.bundleIdentifier()?.to_string();
                if crate::is_freely_bundle(&bundle_id) {
                    return None;
                }
                Some(AudioApplication {
                    pid,
                    bundle_id,
                    name: app.localizedName()?.to_string(),
                })
            })
            .collect();
        apps.sort_by(|first, second| first.name.cmp(&second.name));
        apps
    })
}

pub fn microphone_authorization_status() -> AVAuthorizationStatus {
    // This query never starts the device or presents a permission prompt.
    unsafe {
        AVMediaTypeAudio
            .map(|media| AVCaptureDevice::authorizationStatusForMediaType(media))
            .unwrap_or(AVAuthorizationStatus::Restricted)
    }
}

fn system_object() -> AudioObjectID {
    kAudioObjectSystemObject as AudioObjectID
}

fn input_streams_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mScope: kAudioDevicePropertyScopeInput,
        ..global_property(kAudioDevicePropertyStreams)
    }
}

fn microphone_ids() -> impl Iterator<Item = (AudioObjectID, String)> {
    read_object_ids(
        system_object(),
        &global_property(kAudioHardwarePropertyDevices),
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|device| {
        let uid = read_device_string(device, kAudioDevicePropertyDeviceUID)?;
        (!uid.is_empty()
            && !uid.starts_with(PRIVATE_TAP_DEVICE_PREFIX)
            && read_object_ids(device, &input_streams_address()).is_ok_and(|ids| !ids.is_empty()))
        .then_some((device, uid))
    })
}

/// Enumerates Core Audio input devices without changing the system default.
pub fn list_microphones() -> Vec<MicrophoneDevice> {
    microphone_ids()
        .map(|(device, id)| MicrophoneDevice {
            id,
            name: read_device_string(device, kAudioObjectPropertyName).unwrap_or_default(),
        })
        .collect()
}

pub fn default_input_device_id() -> Option<AudioObjectID> {
    let mut device: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            system_object(),
            NonNull::from(&global_property(kAudioHardwarePropertyDefaultInputDevice)),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<AudioObjectID>() && device != 0).then_some(device)
}

fn read_device_string(device: AudioObjectID, selector: u32) -> Option<String> {
    let mut pointer: *mut CFString = std::ptr::null_mut();
    let mut size = size_of::<*mut CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&global_property(selector)),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut pointer).cast(),
        )
    };
    if status != 0 || size as usize != size_of::<*mut CFString>() {
        return None;
    }
    let value = unsafe { CFRetained::from_raw(NonNull::new(pointer)?) };
    Some(value.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SampleEncoding {
    Float32,
    Signed16,
    Signed32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PcmFormat {
    sample_rate: f64,
    encoding: SampleEncoding,
}

fn read_format(object: AudioObjectID, selector: u32) -> Result<PcmFormat, AudioCaptureError> {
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

fn raw_uptime_ns() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) } != 0 {
        return None;
    }
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
        .filter(|ns| *ns != 0)
}

#[derive(Clone, Copy)]
enum HostClock {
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

struct IoProcContext {
    ingress: Arc<AudioIngress>,
    format: PcmFormat,
    scratch_mono: Mutex<Box<[f32]>>,
    clock: HostClock,
    active: AtomicBool,
}

fn require_open_ingress(ingress: &AudioIngress) -> Result<(), AudioCaptureError> {
    if ingress.is_accepting() {
        Ok(())
    } else {
        Err(AudioCaptureError::Configuration(
            "Capture was stopped.".into(),
        ))
    }
}

impl IoProcContext {
    fn check_start(&self) -> Result<(), AudioCaptureError> {
        require_open_ingress(&self.ingress)?;
        if !self.active.load(Ordering::Acquire) {
            return Err(AudioCaptureError::Configuration(
                "The selected audio source changed while starting. Select it again to resume."
                    .into(),
            ));
        }
        Ok(())
    }

    fn fail(&self, message: &'static str) {
        self.active.store(false, Ordering::Release);
        self.ingress.fail(message);
    }

    fn fail_realtime(&self, reason: RealtimeCaptureFailure) {
        self.active.store(false, Ordering::Release);
        self.ingress.fail_realtime(reason);
    }

    // SAFETY: The HAL supplies a live variable-length AudioBufferList and AudioTimeStamp
    // for this callback. PCM layout was checked before the device began delivering buffers.
    unsafe fn receive(&self, input: NonNull<AudioBufferList>, time: NonNull<AudioTimeStamp>) {
        if !self.active.load(Ordering::Acquire) || !self.ingress.is_accepting() {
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
        let qa = matches!(self.clock, HostClock::Qa(_));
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
        if self.active.load(Ordering::Acquire) {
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
            || byte_size % bytes_per_frame != 0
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

type PropertyChangeBlock = RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>;

struct PropertyListener {
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    block: PropertyChangeBlock,
}

impl PropertyListener {
    fn attach(
        object: AudioObjectID,
        address: AudioObjectPropertyAddress,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, AudioCaptureError> {
        let block = RcBlock::new(move |_, _| callback());
        let status = unsafe {
            AudioObjectAddPropertyListenerBlock(
                object,
                NonNull::from(&address),
                None,
                RcBlock::as_ptr(&block),
            )
        };
        check_status(status, "could not observe the selected source")?;
        Ok(Self {
            object,
            address,
            block,
        })
    }
}

impl Drop for PropertyListener {
    fn drop(&mut self) {
        let status = unsafe {
            AudioObjectRemovePropertyListenerBlock(
                self.object,
                NonNull::from(&self.address),
                None,
                RcBlock::as_ptr(&self.block),
            )
        };
        warn_stop_error(status, "remove the property listener");
    }
}

struct ApplicationExitObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl ApplicationExitObserver {
    fn attach(pid: i32, context: &Arc<IoProcContext>) -> Self {
        let context = Arc::downgrade(context);
        let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
            let notification = unsafe { notification.as_ref() };
            let application = notification
                .userInfo()
                .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }.as_ref()))
                .and_then(|entry: Retained<AnyObject>| {
                    entry.downcast::<NSRunningApplication>().ok()
                });
            if application.is_some_and(|app| app.processIdentifier() == pid) {
                if let Some(context) = context.upgrade() {
                    context.fail(
                        "The selected meeting application exited. Select it again to resume.",
                    );
                }
            }
        });
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidTerminateApplicationNotification),
                None,
                None,
                &block,
            )
        };
        Self { center, token }
    }
}

impl Drop for ApplicationExitObserver {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver(self.token.as_ref()) };
    }
}

struct TapAggregate {
    device: AudioObjectID,
    // Keep the tap alive until the aggregate device has been destroyed.
    _tap: Arc<CoreAudioProcessTap>,
}

impl Drop for TapAggregate {
    fn drop(&mut self) {
        let status = unsafe { AudioHardwareDestroyAggregateDevice(self.device) };
        warn_stop_error(status, "destroy the private aggregate device");
    }
}

/// Owns a microphone input or a private aggregate built around a process tap.
pub struct CoreAudioInputStream {
    device: AudioObjectID,
    io_proc_id: AudioDeviceIOProcID,
    context: Arc<IoProcContext>,
    listeners: Vec<PropertyListener>,
    application_exit: Option<ApplicationExitObserver>,
    aggregate: Option<TapAggregate>,
}

// SAFETY: Core Audio accepts stop/remove calls off the creating thread. Registered property blocks
// only capture Send + Sync closures and the HAL owns its own block copies. NotificationCenter
// supports observer removal on any thread, and its opaque token is only used for removal.
unsafe impl Send for CoreAudioInputStream {}

impl CoreAudioInputStream {
    pub fn start_microphone(
        device_uid: Option<&str>,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        require_open_ingress(&ingress)?;
        if microphone_authorization_status() != AVAuthorizationStatus::Authorized {
            return Err(AudioCaptureError::Denied);
        }
        let device = match device_uid {
            Some(uid) => microphone_ids().find_map(|(device, id)| (id == uid).then_some(device)),
            None => default_input_device_id(),
        }
        .ok_or(AudioCaptureError::NoDevice)?;
        let streams = read_object_ids(device, &input_streams_address())
            .map_err(|_| AudioCaptureError::NoDevice)?;
        let first = streams.first().ok_or(AudioCaptureError::NoDevice)?;
        let format = read_format(*first, kAudioStreamPropertyVirtualFormat)?;
        let mut capture = Self::new(device, ingress, format, None, None)?;
        capture.watch_device_change(
            device,
            input_streams_address(),
            "The selected microphone's streams changed. Resume the source.",
        )?;
        for &stream in &streams {
            capture.watch_device_change(
                stream,
                global_property(kAudioStreamPropertyVirtualFormat),
                "The selected microphone's format changed. Resume the source.",
            )?;
        }
        if device_uid.is_none() {
            capture.watch_device_change(
                system_object(),
                global_property(kAudioHardwarePropertyDefaultInputDevice),
                "The default microphone changed. Resume the source to use the new input.",
            )?;
            if default_input_device_id() != Some(device) {
                return Err(AudioCaptureError::NoDevice);
            }
        }
        if !read_object_ids(device, &input_streams_address()).is_ok_and(|ids| ids == streams)
            || streams
                .iter()
                .any(|&stream| read_format(stream, kAudioStreamPropertyVirtualFormat) != Ok(format))
        {
            return Err(AudioCaptureError::InvalidFormat);
        }
        capture.start()?;
        Ok(capture)
    }

    pub fn start_process_tap(
        scope: CaptureScope,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        require_open_ingress(&ingress)?;
        let tap = CoreAudioProcessTap::create(scope).map_err(tap_capture_error)?;
        Self::process_tap(tap, ingress, None)
    }

    /// Exact-process tap for QA. Packet timestamps are seconds from the returned anchor.
    pub fn start_qa_process_tap(
        pid: i32,
        bundle_id: String,
        ingress: Arc<AudioIngress>,
    ) -> Result<(Self, QaAudioClockAnchor, QaAudioPlayer), AudioCaptureError> {
        let anchor = QaAudioClockAnchor::sample()?;
        let tap = CoreAudioProcessTap::create_qa_application(pid, bundle_id)
            .map_err(tap_capture_error)?;
        let player = tap
            .qa_player()
            .cloned()
            .ok_or(AudioCaptureError::NoApplication)?;
        let capture = Self::process_tap(tap, ingress, Some(HostClock::Qa(anchor)))?;
        Ok((capture, anchor, player))
    }

    fn process_tap(
        tap: CoreAudioProcessTap,
        ingress: Arc<AudioIngress>,
        clock: Option<HostClock>,
    ) -> Result<Self, AudioCaptureError> {
        // Creating the tap can wait on a permission prompt past Pause or End.
        require_open_ingress(&ingress)?;
        let tap = Arc::new(tap);
        let tap_id = tap.tap_id();
        let format = read_format(tap_id, kAudioTapPropertyFormat)?;
        let device = create_tap_aggregate_device(tap.tap_uid())?;
        let aggregate = TapAggregate {
            device,
            _tap: Arc::clone(&tap),
        };
        let mut capture = Self::new(device, ingress, format, Some(aggregate), clock)?;
        capture.watch_device_change(
            tap_id,
            global_property(kAudioTapPropertyFormat),
            "System audio format changed. Resume the selected source.",
        )?;
        if let CaptureScope::Application { pid, .. } = tap.scope() {
            capture.application_exit =
                Some(ApplicationExitObserver::attach(*pid, &capture.context));
        }
        let tap_ref = Arc::downgrade(&tap);
        let context = Arc::downgrade(&capture.context);
        capture.listeners.push(PropertyListener::attach(
            system_object(),
            global_property(kAudioHardwarePropertyProcessObjectList),
            move || {
                if let (Some(tap), Some(context)) = (tap_ref.upgrade(), context.upgrade()) {
                    if context.active.load(Ordering::Acquire) && !tap.scope_is_current() {
                        context.fail("The system audio source changed. Select it again to resume.");
                    }
                }
            },
        )?);
        if !tap.scope_is_current() {
            return Err(AudioCaptureError::NoApplication);
        }
        if read_format(tap_id, kAudioTapPropertyFormat)? != format {
            return Err(AudioCaptureError::InvalidFormat);
        }
        capture.start()?;
        Ok(capture)
    }

    fn new(
        device: AudioObjectID,
        ingress: Arc<AudioIngress>,
        format: PcmFormat,
        aggregate: Option<TapAggregate>,
        clock: Option<HostClock>,
    ) -> Result<Self, AudioCaptureError> {
        let context = Arc::new(IoProcContext {
            ingress,
            format,
            scratch_mono: Mutex::new(vec![0.0; MAX_CALLBACK_FRAMES].into_boxed_slice()),
            clock: match clock {
                Some(clock) => clock,
                None => HostClock::new()?,
            },
            active: AtomicBool::new(true),
        });
        let mut capture = Self {
            device,
            io_proc_id: None,
            context,
            listeners: Vec::new(),
            application_exit: None,
            aggregate,
        };
        capture.watch_device_change(
            device,
            global_property(kAudioDevicePropertyDeviceIsAlive),
            "The selected audio device disconnected. Select it again to resume.",
        )?;
        capture.watch_device_change(
            device,
            global_property(kAudioDevicePropertyNominalSampleRate),
            "The selected audio device's sample rate changed. Resume the source.",
        )?;
        Ok(capture)
    }

    fn watch_device_change(
        &mut self,
        device: AudioObjectID,
        address: AudioObjectPropertyAddress,
        message: &'static str,
    ) -> Result<(), AudioCaptureError> {
        let context = Arc::downgrade(&self.context);
        self.listeners
            .push(PropertyListener::attach(device, address, move || {
                if let Some(context) = context.upgrade() {
                    context.fail(message);
                }
            })?);
        Ok(())
    }

    fn start(&mut self) -> Result<(), AudioCaptureError> {
        let context = Arc::downgrade(&self.context);
        let block = RcBlock::new(move |_, input, time, _, _| {
            if let Some(context) = context.upgrade() {
                unsafe { context.receive(input, time) };
            }
        });
        // HAL Block_copy's this callback. It holds a Weak, so even failed deregistration
        // cannot leave an OS callback accessing freed PCM state or an open ingress.
        let status = unsafe {
            AudioDeviceCreateIOProcIDWithBlock(
                NonNull::from(&mut self.io_proc_id),
                self.device,
                None,
                RcBlock::as_ptr(&block),
            )
        };
        check_status(status, "could not register the selected audio input")?;
        if self.io_proc_id.is_none() {
            return Err(AudioCaptureError::Configuration(
                "Core Audio did not return an input callback identifier.".into(),
            ));
        }
        // Permission, route or consent can change while HAL sets up the callback.
        // Drop tears down the device if the request is retired during Start.
        self.context.check_start()?;
        let status = unsafe { AudioDeviceStart(self.device, self.io_proc_id) };
        check_status(status, "could not start the selected audio input")?;
        self.context.check_start()
    }

    pub fn stop(self) {
        drop(self);
    }

    /// Stop HAL before draining the final QA packets. Ordinary stop closes and discards them.
    pub fn finish_qa(mut self) -> Result<freely_audio::AudioIngressBatch, AudioCaptureError> {
        if !matches!(self.context.clock, HostClock::Qa(_)) {
            return Err(AudioCaptureError::Configuration(
                "Expected a QA audio tap.".into(),
            ));
        }
        let id = self.io_proc_id.ok_or_else(|| {
            AudioCaptureError::Configuration("The QA audio callback is unavailable.".into())
        })?;
        check_status(
            unsafe { AudioDeviceStop(self.device, Some(id)) },
            "stop the QA input device",
        )?;
        self.context.active.store(false, Ordering::Release);
        check_status(
            unsafe { AudioDeviceDestroyIOProcID(self.device, Some(id)) },
            "destroy the QA audio callback",
        )?;
        self.io_proc_id = None;
        if !self
            .aggregate
            .as_ref()
            .is_some_and(|device| device._tap.scope_is_current())
        {
            return Err(AudioCaptureError::NoApplication);
        }
        let _settled = self.context.scratch_mono.lock();
        Ok(self.context.ingress.drain_batch())
    }
}

fn tap_capture_error(error: AudioTapError) -> AudioCaptureError {
    match error {
        AudioTapError::TargetNotRunning => AudioCaptureError::NoApplication,
        AudioTapError::PermissionDenied(_) => AudioCaptureError::Denied,
        other => AudioCaptureError::Configuration(other.to_string()),
    }
}

impl Drop for CoreAudioInputStream {
    fn drop(&mut self) {
        self.context.active.store(false, Ordering::Release);
        self.context.ingress.close();
        self.application_exit.take();
        self.listeners.clear();
        if let Some(io_proc_id) = self.io_proc_id.take() {
            let status = unsafe { AudioDeviceStop(self.device, Some(io_proc_id)) };
            warn_stop_error(status, "stop the input device");
            let status = unsafe { AudioDeviceDestroyIOProcID(self.device, Some(io_proc_id)) };
            warn_stop_error(status, "destroy the input callback");
        }
        self.aggregate.take();
    }
}

fn check_status(status: i32, action: &'static str) -> Result<(), AudioCaptureError> {
    match status {
        0 => Ok(()),
        PERMISSION_ERROR => Err(AudioCaptureError::Denied),
        _ => Err(AudioCaptureError::Configuration(format!(
            "Core Audio {action} ({status})."
        ))),
    }
}

fn warn_stop_error(status: i32, action: &'static str) {
    if status != 0 {
        tracing::warn!(status, action, "Core Audio cleanup failed");
    }
}

fn create_tap_aggregate_device(tap_uid: &str) -> Result<AudioObjectID, AudioCaptureError> {
    let uid = format!("{PRIVATE_TAP_DEVICE_PREFIX}{}", Uuid::new_v4());
    let k_name = CFString::from_str(kAudioAggregateDeviceNameKey.to_str().unwrap());
    let v_name = CFString::from_str("Freely Audio Tap Device");
    let k_uid = CFString::from_str(kAudioAggregateDeviceUIDKey.to_str().unwrap());
    let v_uid = CFString::from_str(&uid);
    let k_private = CFString::from_str(kAudioAggregateDeviceIsPrivateKey.to_str().unwrap());
    let private = CFNumber::new_i32(1);
    let k_tap_list = CFString::from_str(kAudioAggregateDeviceTapListKey.to_str().unwrap());
    let k_sub_tap_uid = CFString::from_str(kAudioSubTapUIDKey.to_str().unwrap());
    let v_sub_tap_uid = CFString::from_str(tap_uid);

    let tap: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&[&*k_sub_tap_uid], &[v_sub_tap_uid.as_ref()]);
    let tap_array = CFArray::from_retained_objects(&[tap]);
    // Leave TapAutoStart unset so AudioDeviceStart can return while the selected app is silent.
    let description: CFRetained<CFDictionary<CFString, CFType>> = CFDictionary::from_slices(
        &[&*k_name, &*k_uid, &*k_private, &*k_tap_list],
        &[
            v_name.as_ref(),
            v_uid.as_ref(),
            private.as_ref(),
            tap_array.as_ref(),
        ],
    );
    let mut device = 0;
    let status = unsafe {
        AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut device))
    };
    check_status(status, "could not create the private audio device")?;
    if device == 0 {
        return Err(AudioCaptureError::Configuration(
            "Core Audio did not return a private audio device identifier.".into(),
        ));
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_start_skips_both_input_selection_and_tap_creation() {
        let ingress = Arc::new(AudioIngress::default());
        ingress.close();
        // Neither source exists, so even a regression cannot start capture.
        let scope = CaptureScope::Application {
            pid: std::process::id() as i32,
            bundle_id: "local.freely.nonexistent".into(),
        };
        for result in [
            CoreAudioInputStream::start_process_tap(scope, ingress.clone()),
            CoreAudioInputStream::start_microphone(Some(""), ingress),
        ] {
            assert!(matches!(result, Err(AudioCaptureError::Configuration(_))));
        }
    }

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
    fn enumerates_local_sources_without_mutating_default_device() {
        let before = default_input_device_id();
        let _ = list_microphones();
        let _ = list_audio_applications();
        let _ = microphone_authorization_status();
        assert_eq!(before, default_input_device_id());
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
