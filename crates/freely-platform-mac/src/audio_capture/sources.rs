//! Permission-free discovery of selectable input devices and running apps.

use super::PRIVATE_TAP_DEVICE_PREFIX;
use crate::audio_properties::{
    global_property, read_device_name, read_device_uid, read_object_ids,
};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_audio::{
    kAudioDevicePropertyScopeInput, kAudioDevicePropertyStreams,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectSystemObject, AudioObjectGetPropertyData, AudioObjectID,
    AudioObjectPropertyAddress,
};
use objc2_foundation::NSString;
use std::mem::size_of;
use std::ptr::NonNull;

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

/// The name of an installed app, running or not.
pub fn application_name(bundle_id: &str) -> Option<String> {
    autoreleasepool(|_| {
        let file = NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?
            .lastPathComponent()?
            .to_string();
        let name = file.strip_suffix(".app").unwrap_or(&file);
        (!name.is_empty()).then(|| name.to_owned())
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

pub(super) fn system_object() -> AudioObjectID {
    kAudioObjectSystemObject as AudioObjectID
}

pub(super) fn input_streams_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mScope: kAudioDevicePropertyScopeInput,
        ..global_property(kAudioDevicePropertyStreams)
    }
}

pub(super) fn microphone_ids() -> impl Iterator<Item = (AudioObjectID, String)> {
    read_object_ids(
        system_object(),
        &global_property(kAudioHardwarePropertyDevices),
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|device| {
        let uid = read_device_uid(device)?;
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
            name: read_device_name(device).unwrap_or_default(),
        })
        .collect()
}

/// The input macOS uses by default, with the name people know it by.
pub fn default_microphone() -> Option<MicrophoneDevice> {
    let device = default_input_device_id()?;
    Some(MicrophoneDevice {
        id: read_device_uid(device).unwrap_or_default(),
        name: read_device_name(device).unwrap_or_default(),
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enumerates_local_sources_without_mutating_default_device() {
        let before = default_input_device_id();
        let _ = list_microphones();
        let _ = list_audio_applications();
        let _ = microphone_authorization_status();
        assert_eq!(before, default_input_device_id());
    }
}
