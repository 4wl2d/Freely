//! Core Audio HAL properties shared by input discovery and process taps.
//! Fixed-size values and retained CFStrings must have exactly their advertised
//! size. Object lists may shrink between the size query and the read.

use objc2_core_audio::{
    kAudioDevicePropertyDeviceUID, kAudioHardwareBadPropertySizeError,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioProcessPropertyBundleID, kAudioProcessPropertyPID, kAudioTapPropertyUID,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress,
};
use objc2_core_foundation::{CFRetained, CFString};
use std::mem::size_of;
use std::ptr::NonNull;

pub(crate) const PERMISSION_ERROR: i32 = i32::from_be_bytes(*b"!prm");

pub(crate) fn global_property(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

pub(crate) fn read_object_ids(
    object_id: AudioObjectID,
    addr: &AudioObjectPropertyAddress,
) -> Result<Vec<AudioObjectID>, i32> {
    let mut byte_size: u32 = 0;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object_id,
            NonNull::from(addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut byte_size),
        )
    };
    if status != 0 {
        return Err(status);
    }
    if byte_size == 0 {
        return Ok(Vec::new());
    }
    let item_size = size_of::<AudioObjectID>();
    let capacity = byte_size as usize;
    if !capacity.is_multiple_of(item_size) {
        return Err(kAudioHardwareBadPropertySizeError);
    }
    let mut ids = vec![0; capacity / item_size];
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            NonNull::from(addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut byte_size),
            NonNull::from(ids.as_mut_slice()).cast(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    let bytes_read = byte_size as usize;
    if bytes_read > capacity || !bytes_read.is_multiple_of(item_size) {
        return Err(kAudioHardwareBadPropertySizeError);
    }
    ids.truncate(bytes_read / item_size);
    Ok(ids)
}

pub(crate) fn read_process_pid(object_id: AudioObjectID) -> Option<i32> {
    let mut pid: i32 = 0;
    let mut size = size_of::<i32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            NonNull::from(&global_property(kAudioProcessPropertyPID)),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut pid).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<i32>()).then_some(pid)
}

pub(crate) fn read_process_bundle_id(object_id: AudioObjectID) -> Option<String> {
    read_string(object_id, kAudioProcessPropertyBundleID)
}

pub(crate) fn read_tap_uid(tap: AudioObjectID) -> Option<String> {
    read_string(tap, kAudioTapPropertyUID)
}

pub(crate) fn read_device_uid(device: AudioObjectID) -> Option<String> {
    read_string(device, kAudioDevicePropertyDeviceUID)
}

pub(crate) fn read_device_name(device: AudioObjectID) -> Option<String> {
    read_string(device, kAudioObjectPropertyName)
}

// Only the four selectors above return caller-owned strings. Keep this
// implementation private so arbitrary HAL properties cannot be cast to strings.
fn read_string(object: AudioObjectID, selector: u32) -> Option<String> {
    let mut pointer: *mut CFString = std::ptr::null_mut();
    let mut size = size_of::<*mut CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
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
