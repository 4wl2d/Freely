use objc2::rc::{autoreleasepool, Retained};
use objc2::AnyThread;
use objc2_app_kit::NSRunningApplication;
use objc2_core_audio::{
    kAudioHardwareBadPropertySizeError, kAudioHardwarePropertyProcessObjectList,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
    kAudioProcessPropertyBundleID, kAudioProcessPropertyPID, kAudioTapPropertyUID,
    AudioHardwareCreateProcessTap, AudioHardwareDestroyProcessTap, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress, CATapDescription,
    CATapMuteBehavior,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSArray, NSNumber, NSString};
use std::ffi::{c_void, CStr, OsStr};
use std::mem::{size_of, MaybeUninit};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use thiserror::Error;

pub(crate) const PERMISSION_ERROR: i32 = i32::from_be_bytes(*b"!prm");

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AudioProcessEntry {
    pub object_id: u32,
    pub pid: i32,
    pub bundle_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum CaptureScope {
    Application { pid: i32, bundle_id: String },
    AllSystemAudio,
}

#[derive(Debug, Error)]
pub enum AudioTapError {
    #[error("Core Audio OSStatus error: {0}")]
    OsStatus(i32),
    #[error("The selected meeting application is unavailable. Select it again when running.")]
    TargetNotRunning,
    #[error("Core Audio did not supply a valid tap identifier.")]
    InvalidTap,
    #[error("permission denied for system audio capture (OSStatus {0})")]
    PermissionDenied(i32),
}

/// Enumerates registered Core Audio process objects without starting any capture.
pub fn list_audio_processes() -> Result<Vec<AudioProcessEntry>, AudioTapError> {
    let object = kAudioObjectSystemObject as AudioObjectID;
    let address = global_property(kAudioHardwarePropertyProcessObjectList);
    let ids = match read_object_ids(object, &address) {
        Err(status) if status == kAudioHardwareBadPropertySizeError => {
            read_object_ids(object, &address)
        }
        result => result,
    }
    .map_err(AudioTapError::OsStatus)?;
    Ok(ids
        .into_iter()
        .filter_map(|object_id| {
            let pid = read_process_pid(object_id).filter(|&pid| pid > 0)?;
            let bundle_id = read_process_bundle_id(object_id).unwrap_or_default();
            Some(AudioProcessEntry {
                object_id,
                pid,
                bundle_id,
            })
        })
        .collect())
}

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
    if capacity % item_size != 0 {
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
            NonNull::new(ids.as_mut_ptr().cast::<c_void>()).unwrap(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    let bytes_read = byte_size as usize;
    if bytes_read > capacity || bytes_read % item_size != 0 {
        return Err(kAudioHardwareBadPropertySizeError);
    }
    ids.truncate(bytes_read / item_size);
    Ok(ids)
}

fn read_process_pid(object_id: AudioObjectID) -> Option<i32> {
    let addr = AudioObjectPropertyAddress {
        mSelector: kAudioProcessPropertyPID,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut pid: i32 = 0;
    let mut size = std::mem::size_of::<i32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new((&mut pid as *mut i32).cast::<c_void>()).unwrap(),
        )
    };
    if status == 0 {
        Some(pid)
    } else {
        None
    }
}

fn read_process_bundle_id(object_id: AudioObjectID) -> Option<String> {
    let addr = AudioObjectPropertyAddress {
        mSelector: kAudioProcessPropertyBundleID,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut cf_str_ptr: *const CFString = std::ptr::null();
    let mut size = std::mem::size_of::<*const CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new((&mut cf_str_ptr as *mut *const CFString).cast::<c_void>()).unwrap(),
        )
    };
    if status != 0 || cf_str_ptr.is_null() {
        return None;
    }
    let cf_str =
        unsafe { CFRetained::from_raw(NonNull::new_unchecked(cf_str_ptr as *mut CFString)) };
    Some(cf_str.to_string())
}

/// Resolves the selected application instance and its audio helpers. A bundle prefix alone
/// cannot establish that another application or a second instance belongs to this selection.
pub fn resolve_target_process_objects(
    processes: &[AudioProcessEntry],
    target_pid: i32,
    target_bundle_id: &str,
    own_pid: i32,
) -> Result<Vec<u32>, AudioTapError> {
    matching_processes(processes, target_pid, target_bundle_id, own_pid, |pid| {
        is_descendant_of(pid, target_pid)
    })
}

fn matching_processes(
    processes: &[AudioProcessEntry],
    target_pid: i32,
    target_bundle_id: &str,
    own_pid: i32,
    is_descendant: impl Fn(i32) -> bool,
) -> Result<Vec<u32>, AudioTapError> {
    let identifier = target_bundle_id.trim().to_ascii_lowercase();
    if target_pid <= 0
        || target_pid == own_pid
        || identifier.is_empty()
        || crate::is_freely_bundle(&identifier)
    {
        return Err(AudioTapError::TargetNotRunning);
    }
    let helper_prefix = format!("{identifier}.");
    let mut matched: Vec<u32> = processes
        .iter()
        .filter(|p| {
            if p.pid <= 0 || p.pid == own_pid || p.object_id == 0 {
                return false;
            }
            let bundle = p.bundle_id.to_ascii_lowercase();
            if p.pid == target_pid {
                bundle == identifier
            } else {
                (bundle == identifier || bundle.starts_with(&helper_prefix)) && is_descendant(p.pid)
            }
        })
        .map(|p| p.object_id)
        .collect();
    if matched.is_empty() {
        return Err(AudioTapError::TargetNotRunning);
    }
    matched.sort_unstable();
    matched.dedup();
    Ok(matched)
}

fn is_descendant_of(mut pid: i32, root: i32) -> bool {
    // Walk only plausible helper processes. Bound the walk even if the process table changes.
    for _ in 0..64 {
        let Some(info) = process_info(pid) else {
            return false;
        };
        let parent = info.pbi_ppid as i32;
        if parent == root {
            return true;
        }
        if parent <= 1 || parent == pid {
            return false;
        }
        pid = parent;
    }
    false
}

fn process_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let bytes = size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            bytes,
        )
    };
    (read == bytes).then(|| unsafe { info.assume_init() })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QaAudioPlayer {
    pub pid: i32,
    pub bundle_id: String,
    pub executable: PathBuf,
    pub started_unix_micros: u64,
}

impl QaAudioPlayer {
    fn read(pid: i32, bundle_id: &str) -> Option<Self> {
        let before = process_info(pid)?;
        let mut path = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let count = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        if count <= 0 || count as usize > path.len() {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&path).ok()?;
        let executable = PathBuf::from(OsStr::from_bytes(path.to_bytes()));
        executable.to_str()?;
        let after = process_info(pid)?;
        if !executable.is_absolute()
            || before.pbi_start_tvsec == 0
            || before.pbi_start_tvsec != after.pbi_start_tvsec
            || before.pbi_start_tvusec != after.pbi_start_tvusec
            || before.pbi_uid != after.pbi_uid
            || before.pbi_uid != unsafe { libc::geteuid() }
        {
            return None;
        }
        Some(Self {
            pid,
            bundle_id: bundle_id.to_owned(),
            executable,
            started_unix_micros: before
                .pbi_start_tvsec
                .checked_mul(1_000_000)?
                .checked_add(before.pbi_start_tvusec)?,
        })
    }

    fn resolve(&self, processes: &[AudioProcessEntry]) -> Result<Vec<u32>, AudioTapError> {
        let mut ids: Vec<_> = processes
            .iter()
            .filter(|entry| {
                entry.pid == self.pid && entry.bundle_id == self.bundle_id && entry.object_id != 0
            })
            .map(|entry| entry.object_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Err(AudioTapError::TargetNotRunning);
        }
        Ok(ids)
    }
}

#[test]
fn qa_scope_requires_an_exact_player_audio_object() {
    let player = QaAudioPlayer {
        pid: 42,
        bundle_id: "local.freely.capture-fixture".into(),
        executable: PathBuf::from("/fixture"),
        started_unix_micros: 1,
    };
    let helper = AudioProcessEntry {
        object_id: 11,
        pid: 43,
        bundle_id: player.bundle_id.clone(),
    };
    assert!(player.resolve(std::slice::from_ref(&helper)).is_err());
    let selected = AudioProcessEntry {
        object_id: 13,
        pid: 42,
        bundle_id: player.bundle_id.clone(),
    };
    assert_eq!(player.resolve(&[helper, selected]).unwrap(), [13]);
}

fn own_objects(processes: &[AudioProcessEntry]) -> Vec<u32> {
    let own_pid = std::process::id() as i32;
    let mut ids: Vec<_> = processes
        .iter()
        .filter(|entry| entry.pid == own_pid || crate::is_freely_bundle(&entry.bundle_id))
        .map(|entry| entry.object_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn exclusions_cover_helpers(processes: &[AudioProcessEntry], excluded: &[u32]) -> bool {
    // Hiding a panel may remove its object. A new helper outside the tap's
    // exclusion list must stop this source until a fresh tap is authorized.
    own_objects(processes)
        .iter()
        .all(|id| excluded.binary_search(id).is_ok())
}

/// RAII handle around a Core Audio Process Tap (`AudioHardwareCreateProcessTap`).
///
/// Uses the audio-only purpose string `NSAudioCaptureUsageDescription`.
pub struct CoreAudioProcessTap {
    tap_id: AudioObjectID,
    tap_uid: String,
    scope: CaptureScope,
    included_objects: Vec<u32>,
    excluded_objects: Vec<u32>,
    application: Option<Retained<NSRunningApplication>>,
    qa_player: Option<QaAudioPlayer>,
}

impl CoreAudioProcessTap {
    pub fn create(scope: CaptureScope) -> Result<Self, AudioTapError> {
        autoreleasepool(|_| Self::create_in_pool(scope, None))
    }

    pub(crate) fn create_qa_application(
        pid: i32,
        bundle_id: String,
    ) -> Result<Self, AudioTapError> {
        let player = QaAudioPlayer::read(pid, &bundle_id).ok_or(AudioTapError::TargetNotRunning)?;
        let scope = CaptureScope::Application { pid, bundle_id };
        autoreleasepool(|_| Self::create_in_pool(scope, Some(player)))
    }

    fn create_in_pool(
        scope: CaptureScope,
        qa_player: Option<QaAudioPlayer>,
    ) -> Result<Self, AudioTapError> {
        let own_pid = std::process::id() as i32;
        let application = match &scope {
            CaptureScope::Application { pid, bundle_id } => {
                let app = NSRunningApplication::runningApplicationWithProcessIdentifier(*pid)
                    .filter(|app| !app.isTerminated() && *pid != own_pid)
                    .ok_or(AudioTapError::TargetNotRunning)?;
                if !app
                    .bundleIdentifier()
                    .is_some_and(|id| id.to_string() == *bundle_id)
                {
                    return Err(AudioTapError::TargetNotRunning);
                }
                Some(app)
            }
            CaptureScope::AllSystemAudio => None,
        };
        let processes = list_audio_processes()?;
        let (objects, global) = if let Some(player) = &qa_player {
            if QaAudioPlayer::read(player.pid, &player.bundle_id).as_ref() != Some(player) {
                return Err(AudioTapError::TargetNotRunning);
            }
            (player.resolve(&processes)?, false)
        } else {
            match &scope {
                CaptureScope::Application { pid, bundle_id } => (
                    resolve_target_process_objects(&processes, *pid, bundle_id, own_pid)?,
                    false,
                ),
                CaptureScope::AllSystemAudio => (own_objects(&processes), true),
            }
        };
        let nums: Vec<_> = objects.iter().copied().map(NSNumber::new_u32).collect();
        let refs: Vec<_> = nums.iter().map(|number| &**number).collect();
        let ids = NSArray::from_slice(&refs);
        let desc = unsafe {
            if global {
                CATapDescription::initMonoGlobalTapButExcludeProcesses(
                    CATapDescription::alloc(),
                    &ids,
                )
            } else {
                CATapDescription::initMonoMixdownOfProcesses(CATapDescription::alloc(), &ids)
            }
        };
        unsafe {
            let name = NSString::from_str("Freely Audio Tap");
            desc.setName(&name);
            desc.setPrivate(true);
            desc.setMuteBehavior(CATapMuteBehavior::Unmuted);
            if objc2::available!(macos = 26.0) {
                desc.setProcessRestoreEnabled(false);
            }
        }

        let mut tap_id: AudioObjectID = 0;
        let status = unsafe { AudioHardwareCreateProcessTap(Some(&desc), &mut tap_id) };
        if status != 0 {
            if status == PERMISSION_ERROR {
                return Err(AudioTapError::PermissionDenied(status));
            }
            return Err(AudioTapError::OsStatus(status));
        }
        if tap_id == 0 {
            return Err(AudioTapError::InvalidTap);
        }
        let (included_objects, excluded_objects) = if global {
            (Vec::new(), objects)
        } else {
            (objects, Vec::new())
        };
        let mut tap = Self {
            tap_id,
            tap_uid: String::new(),
            scope,
            included_objects,
            excluded_objects,
            application,
            qa_player,
        };
        tap.tap_uid = read_tap_uid(tap_id)
            .filter(|id| !id.is_empty())
            .ok_or(AudioTapError::InvalidTap)?;
        Ok(tap)
    }

    pub fn tap_id(&self) -> AudioObjectID {
        self.tap_id
    }

    pub fn tap_uid(&self) -> &str {
        &self.tap_uid
    }

    pub fn scope(&self) -> &CaptureScope {
        &self.scope
    }

    pub fn included_objects(&self) -> &[u32] {
        &self.included_objects
    }

    pub(crate) fn qa_player(&self) -> Option<&QaAudioPlayer> {
        self.qa_player.as_ref()
    }

    pub(crate) fn scope_is_current(&self) -> bool {
        let Ok(processes) = list_audio_processes() else {
            return false;
        };
        if let Some(player) = &self.qa_player {
            return self
                .application
                .as_ref()
                .is_some_and(|app| !app.isTerminated())
                && QaAudioPlayer::read(player.pid, &player.bundle_id).as_ref() == Some(player)
                && player
                    .resolve(&processes)
                    .is_ok_and(|ids| ids == self.included_objects);
        }
        match &self.scope {
            CaptureScope::Application { pid, bundle_id } => {
                self.application
                    .as_ref()
                    .is_some_and(|app| !app.isTerminated())
                    && resolve_target_process_objects(
                        &processes,
                        *pid,
                        bundle_id,
                        std::process::id() as i32,
                    )
                    .is_ok_and(|ids| ids == self.included_objects)
            }
            CaptureScope::AllSystemAudio => {
                exclusions_cover_helpers(&processes, &self.excluded_objects)
            }
        }
    }
}

impl Drop for CoreAudioProcessTap {
    fn drop(&mut self) {
        if self.tap_id != 0 {
            unsafe {
                let status = AudioHardwareDestroyProcessTap(self.tap_id);
                if status != 0 {
                    tracing::warn!(status, "Core Audio could not destroy the process tap");
                }
            }
            self.tap_id = 0;
        }
    }
}

fn read_tap_uid(tap_id: AudioObjectID) -> Option<String> {
    let addr = AudioObjectPropertyAddress {
        mSelector: kAudioTapPropertyUID,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut cf_str_ptr: *const CFString = std::ptr::null();
    let mut size = std::mem::size_of::<*const CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            tap_id,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new((&mut cf_str_ptr as *mut *const CFString).cast::<c_void>()).unwrap(),
        )
    };
    if status != 0 || size as usize != size_of::<*const CFString>() || cf_str_ptr.is_null() {
        return None;
    }
    let cf_str =
        unsafe { CFRetained::from_raw(NonNull::new_unchecked(cf_str_ptr as *mut CFString)) };
    Some(cf_str.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_excludes_separate_freely_helpers_but_not_similar_application_names() {
        let entries = [
            (1, std::process::id() as i32, ""),
            (2, 42, "local.freely.app.panel"),
            (3, 43, "local.freely.rust-preview.session"),
            (4, 44, "local.freely.app"),
            (5, 45, "local.freely.application"),
        ]
        .map(|(object_id, pid, bundle_id)| AudioProcessEntry {
            object_id,
            pid,
            bundle_id: bundle_id.into(),
        });
        let excluded = own_objects(&entries);
        assert_eq!(excluded, [1, 2, 3, 4]);
        assert!(exclusions_cover_helpers(&entries[2..], &excluded));
        assert!(!exclusions_cover_helpers(&entries, &[1, 3, 4]));
        assert!(matching_processes(&entries, 42, "local.freely.app.panel", 99, |_| false).is_err());
        assert_eq!(
            matching_processes(&entries, 45, "local.freely.application", 99, |_| false).unwrap(),
            [5]
        );
    }

    #[test]
    fn scopes_to_selected_instance_and_its_matching_helpers() {
        let procs = vec![
            AudioProcessEntry {
                object_id: 101,
                pid: 500,
                bundle_id: "com.google.Chrome".into(),
            },
            AudioProcessEntry {
                object_id: 102,
                pid: 501,
                bundle_id: "com.google.Chrome.helper".into(),
            },
            AudioProcessEntry {
                object_id: 103,
                pid: 502,
                bundle_id: "com.google.Chrome.helper.renderer".into(),
            },
            AudioProcessEntry {
                object_id: 104,
                pid: 600,
                bundle_id: "us.zoom.xos".into(),
            },
            AudioProcessEntry {
                object_id: 105,
                pid: 999,
                bundle_id: "com.google.Chrome.helper".into(),
            },
            AudioProcessEntry {
                object_id: 106,
                pid: 503,
                bundle_id: "com.google.Chrome.beta".into(),
            },
            AudioProcessEntry {
                object_id: 107,
                pid: 504,
                bundle_id: "com.google.Chrome".into(),
            },
        ];
        let descendant = |pid| matches!(pid, 501 | 502 | 600 | 999);
        let matched =
            matching_processes(&procs, 500, "com.google.Chrome", 999, descendant).unwrap();
        assert_eq!(matched, vec![101, 102, 103]);
        let missing = matching_processes(&procs, 400, "com.microsoft.teams2", 999, descendant);
        assert!(matches!(missing, Err(AudioTapError::TargetNotRunning)));
        let other_instances: Vec<_> = procs.into_iter().filter(|entry| entry.pid >= 503).collect();
        let exited = matching_processes(&other_instances, 500, "com.google.Chrome", 999, |_| false);
        assert!(matches!(exited, Err(AudioTapError::TargetNotRunning)));
        let self_capture =
            matching_processes(&other_instances, 999, "com.google.Chrome", 999, descendant);
        assert!(matches!(self_capture, Err(AudioTapError::TargetNotRunning)));
    }
}
