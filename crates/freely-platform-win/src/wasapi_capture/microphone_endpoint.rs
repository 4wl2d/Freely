use super::native::capture_error;
use freely_audio::AudioCaptureError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{implement, Result, HRESULT, PCWSTR};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, DEVICE_STATE, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::CoTaskMemFree;

struct EndpointState {
    id: Vec<u16>,
    follows_default: bool,
    invalidated: AtomicBool,
}

impl EndpointState {
    fn matches(&self, id: &PCWSTR) -> bool {
        // Windows owns the null-terminated endpoint ID for the duration of the callback.
        !id.is_null() && unsafe { id.as_wide() } == self.id.as_slice()
    }
}

#[implement(IMMNotificationClient)]
struct DeviceNotifications(Arc<EndpointState>);

impl IMMNotificationClient_Impl for DeviceNotifications_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> Result<()> {
        if state != DEVICE_STATE_ACTIVE && self.0.matches(id) {
            self.0.invalidated.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> Result<()> {
        if self.0.matches(id) {
            self.0.invalidated.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> Result<()> {
        if self.0.follows_default && flow == eCapture && role == eConsole && !self.0.matches(id) {
            self.0.invalidated.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

pub(super) struct MicrophoneEndpoint<'a> {
    enumerator: &'a IMMDeviceEnumerator,
    callback: Option<IMMNotificationClient>,
    state: Arc<EndpointState>,
}

impl<'a> MicrophoneEndpoint<'a> {
    pub(super) fn watch(
        enumerator: &'a IMMDeviceEnumerator,
        device: &IMMDevice,
        follows_default: bool,
    ) -> std::result::Result<Self, AudioCaptureError> {
        let state = Arc::new(EndpointState {
            id: endpoint_id(device)?,
            follows_default,
            invalidated: AtomicBool::new(false),
        });
        let callback: IMMNotificationClient = DeviceNotifications(state.clone()).into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&callback) }
            .map_err(|error| capture_error("register endpoint notification", error))?;
        let watch = Self {
            enumerator,
            callback: Some(callback),
            state,
        };
        // Check again with the subscription in place so a change during setup cannot be missed.
        let current = unsafe { device.GetState() }.map_err(|_| AudioCaptureError::NoDevice)?;
        if current != DEVICE_STATE_ACTIVE {
            return Err(AudioCaptureError::NoDevice);
        }
        if follows_default {
            let default = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .map_err(|_| AudioCaptureError::NoDevice)?;
            if endpoint_id(&default)? != watch.state.id {
                return Err(AudioCaptureError::NoDevice);
            }
        }
        watch.check()?;
        Ok(watch)
    }

    pub(super) fn check(&self) -> std::result::Result<(), AudioCaptureError> {
        if self.state.invalidated.load(Ordering::Acquire) {
            return Err(AudioCaptureError::NoDevice);
        }
        Ok(())
    }
}

impl Drop for MicrophoneEndpoint<'_> {
    fn drop(&mut self) {
        if let Some(callback) = self.callback.take() {
            if let Err(error) = unsafe {
                self.enumerator
                    .UnregisterEndpointNotificationCallback(&callback)
            } {
                if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                    return;
                }
                tracing::warn!(
                    hresult = error.code().0,
                    "microphone notification unregister failed"
                );
                // MMDevice does not AddRef a registered sink. Keep its reference if
                // Windows cannot confirm that it has removed that callback.
                std::mem::forget(callback);
            }
        }
    }
}

pub(super) fn endpoint_id(device: &IMMDevice) -> std::result::Result<Vec<u16>, AudioCaptureError> {
    let id = unsafe { device.GetId() }.map_err(|_| AudioCaptureError::NoDevice)?;
    if id.is_null() {
        return Err(AudioCaptureError::NoDevice);
    }
    // GetId transfers the string to the caller using the COM allocator.
    let units = unsafe { id.as_wide() }.to_vec();
    unsafe { CoTaskMemFree(Some(id.0.cast())) };
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::Media::Audio::{eCommunications, eRender, DEVICE_STATE_DISABLED};

    fn watcher(follows_default: bool) -> (Arc<EndpointState>, IMMNotificationClient) {
        let state = Arc::new(EndpointState {
            id: "owned".encode_utf16().collect(),
            follows_default,
            invalidated: AtomicBool::new(false),
        });
        let callback = DeviceNotifications(state.clone()).into();
        (state, callback)
    }

    #[test]
    fn only_the_default_capture_role_can_invalidate_a_default_microphone_route() {
        let (state, callback) = watcher(true);
        unsafe {
            callback
                .OnDefaultDeviceChanged(eRender, eConsole, w!("other"))
                .unwrap();
            callback
                .OnDefaultDeviceChanged(eCapture, eCommunications, w!("other"))
                .unwrap();
            callback
                .OnDefaultDeviceChanged(eCapture, eConsole, w!("owned"))
                .unwrap();
            callback.OnDeviceRemoved(w!("other")).unwrap();
        }
        assert!(!state.invalidated.load(Ordering::Acquire));
        unsafe { callback.OnDefaultDeviceChanged(eCapture, eConsole, w!("other")) }.unwrap();
        assert!(state.invalidated.load(Ordering::Acquire));
    }

    #[test]
    fn an_explicit_microphone_ignores_default_changes_and_stops_if_its_device_is_disabled() {
        let (state, callback) = watcher(false);
        unsafe {
            callback
                .OnDefaultDeviceChanged(eCapture, eConsole, PCWSTR::null())
                .unwrap();
            callback
                .OnDeviceStateChanged(w!("other"), DEVICE_STATE_DISABLED)
                .unwrap();
        }
        assert!(!state.invalidated.load(Ordering::Acquire));
        unsafe { callback.OnDeviceStateChanged(w!("owned"), DEVICE_STATE_DISABLED) }.unwrap();
        assert!(state.invalidated.load(Ordering::Acquire));
    }
}
