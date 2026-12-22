//! Own the Core Audio device and callback registrations. Every early return
//! after registration follows the same Drop path as an explicit stop.

mod callback;
mod sources;
pub use callback::QaAudioClockAnchor;
pub use sources::{
    application_name, default_input_device_id, default_microphone, list_audio_applications,
    list_microphones, microphone_authorization_status, AudioApplication, MicrophoneDevice,
};

use crate::audio_properties::{global_property, read_object_ids, PERMISSION_ERROR};
use crate::audio_tap::{AudioTapError, CaptureScope, CoreAudioProcessTap, QaAudioPlayer};
use block2::RcBlock;
use callback::{read_format, HostClock, IoProcContext, PcmFormat};
use freely_audio::{AudioCaptureError, AudioIngress};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_av_foundation::AVAuthorizationStatus;
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyNominalSampleRate,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyProcessObjectList,
    kAudioStreamPropertyVirtualFormat, kAudioSubTapUIDKey, kAudioTapPropertyFormat,
    AudioDeviceCreateIOProcIDWithBlock, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID,
    AudioDeviceStart, AudioDeviceStop, AudioHardwareCreateAggregateDevice,
    AudioHardwareDestroyAggregateDevice, AudioObjectAddPropertyListenerBlock, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectRemovePropertyListenerBlock,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use sources::{input_streams_address, microphone_ids, system_object};
use std::ptr::NonNull;
use std::sync::Arc;
use uuid::Uuid;

const PRIVATE_TAP_DEVICE_PREFIX: &str = "local.freely.tap-agg.";

fn require_open_ingress(ingress: &AudioIngress) -> Result<(), AudioCaptureError> {
    if ingress.is_accepting() {
        Ok(())
    } else {
        Err(AudioCaptureError::Configuration(
            "Capture was stopped.".into(),
        ))
    }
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
        require_open_ingress(&ingress)?;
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
                    if context.is_active() && !tap.scope_is_current() {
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
        let context = Arc::new(IoProcContext::new(ingress, format, clock)?);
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
        if !self.context.is_qa() {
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
        self.context.deactivate();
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
        Ok(self.context.drain_qa())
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
        self.context.close();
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
            CoreAudioInputStream::start_qa_process_tap(
                -1,
                "local.freely.nonexistent".into(),
                ingress.clone(),
            )
            .map(|(stream, _, _)| stream),
            CoreAudioInputStream::start_microphone(Some(""), ingress),
        ] {
            assert!(
                matches!(result, Err(AudioCaptureError::Configuration(message)) if message == "Capture was stopped.")
            );
        }
    }
}
