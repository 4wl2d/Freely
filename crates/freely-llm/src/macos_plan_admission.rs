//! Admission for a private Unix channel inherited from an installed FreelyHost.
//! This proof does not acquire a plan grant or access the credential store.

use objc2_core_foundation::{
    CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type, CFURL,
};
use objc2_security::{
    errSecSuccess, kSecCSSigningInformation, kSecCSStrictValidate, kSecCodeInfoTeamIdentifier,
    kSecCodeInfoUnique, kSecGuestAttributePid, SecCSFlags, SecCode, SecRequirement, SecStaticCode,
};
use std::ffi::{CStr, OsStr};
use std::io;
use std::mem::{size_of, MaybeUninit};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

mod package;
pub mod probe;

const HOST_ID: &str = "local.freely.app.host";
const SESSION_ID: &str = "local.freely.app.session";
const PANEL_ID: &str = "local.freely.app.panel";
const HOST_APP: &str = "FreelyHost.app";
const HOST_EXECUTABLE: &str = "Contents/MacOS/FreelyHost";
const SESSION_EXECUTABLE: &str = "FreelySession.app/Contents/MacOS/FreelySession";
const PANEL_EXECUTABLE: &str = "FreelyPanel.app/Contents/MacOS/FreelyPanel";
const CDHASH_BYTES: usize = 20;

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Freely could not verify the installed ChatGPT helpers",
    )
}

/// The original direct parent of this helper. Retain the proof and check it
/// again when accepting the host's typed initialization.
pub struct PlanParent {
    parent: ParentProcess,
    executable: PathBuf,
    requirement: String,
}

impl PlanParent {
    /// The endpoint comes from the spawn allowlist, not from a listening socket.
    /// The channel alone cannot authorize the eventual credential owner.
    pub fn authenticate(inherited: OwnedFd) -> io::Result<(Self, UnixStream)> {
        let channel = private_channel(inherited)?;
        Ok((Self::verify_host()?, channel))
    }

    /// Adopt the data endpoint and the independent host-owned End endpoint.
    /// Both become close-on-exec before any Security framework operation.
    pub fn authenticate_with_end(
        data: OwnedFd,
        end: OwnedFd,
    ) -> io::Result<(Self, UnixStream, UnixStream)> {
        let data = private_channel(data)?;
        let end = private_channel(end)?;
        Ok((Self::verify_host()?, data, end))
    }

    pub fn authenticate_owner_channels(
        data: OwnedFd,
        end: OwnedFd,
        control: OwnedFd,
    ) -> io::Result<(Self, UnixStream, UnixStream, UnixStream)> {
        let control = private_channel(control)?;
        let (parent, data, end) = Self::authenticate_with_end(data, end)?;
        Ok((parent, data, end, control))
    }

    fn verify_host() -> io::Result<Self> {
        let parent = ParentProcess::current()?;
        let session = std::env::current_exe()?.canonicalize()?;
        let host_app = host_app_for_session(&session).ok_or_else(denied)?;
        let expected_executable = host_app.join(HOST_EXECUTABLE);
        // The signed bundle uses a real sibling, not a redirected helper.
        if expected_executable.canonicalize()? != expected_executable
            || parent.executable()?.canonicalize()? != expected_executable
        {
            return Err(denied());
        }
        let identity = Self {
            parent,
            executable: expected_executable,
            requirement: installed_sibling_requirement(SESSION_ID, HOST_ID, &host_app)?,
        };
        identity.check_current()?;
        Ok(identity)
    }

    pub fn check_current(&self) -> io::Result<()> {
        self.parent.check_current()?;
        if self.parent.executable()?.canonicalize()? != self.executable {
            return Err(denied());
        }
        let host = guest_code(self.parent.pid)?;
        let requirement = parse_requirement(&self.requirement)?;
        // A parent can exec another executable without changing its PID or
        // start time. Check the running code each time the proof is used.
        success(unsafe { host.check_validity(SecCSFlags::DefaultFlags, Some(&requirement)) })?;
        self.parent.check_current()
    }
}

/// Preflight in the settings role before requesting credentials or spending
/// plan usage. The meeting owner still authenticates its private channels.
pub fn settings_can_use_plan() -> bool {
    PlanParent::verify_host().is_ok()
}

/// Pin the installed code before passing private endpoints to a child. The
/// same requirement must hold for the running image before sending commands.
pub struct PlanChild {
    executable: PathBuf,
    requirement: CFRetained<SecRequirement>,
}

impl PlanChild {
    pub fn session() -> io::Result<Self> {
        Self::installed(SESSION_ID, SESSION_EXECUTABLE)
    }

    pub fn panel() -> io::Result<Self> {
        Self::installed(PANEL_ID, PANEL_EXECUTABLE)
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// The host must retain its Child without reaping it during this check.
    pub fn verify(self, child_pid: u32) -> io::Result<()> {
        let pid = libc::pid_t::try_from(child_pid).map_err(|_| denied())?;
        let before = process_info(pid)?;
        let host_pid = unsafe { libc::getpid() } as u32;
        if before.pbi_ppid != host_pid
            || process_executable(pid)?.canonicalize()? != self.executable
        {
            return Err(denied());
        }
        let child = guest_code(pid)?;
        success(unsafe {
            child.check_validity(SecCSFlags::DefaultFlags, Some(&self.requirement))
        })?;
        let after = process_info(pid)?;
        if after.pbi_ppid != host_pid
            || before.pbi_start_tvsec != after.pbi_start_tvsec
            || before.pbi_start_tvusec != after.pbi_start_tvusec
        {
            return Err(denied());
        }
        Ok(())
    }

    fn installed(child_id: &str, relative_path: &str) -> io::Result<Self> {
        let executable = installed_child(relative_path)?;
        let app = executable.ancestors().nth(3).ok_or_else(denied)?;
        let requirement =
            parse_requirement(&installed_sibling_requirement(HOST_ID, child_id, app)?)?;
        Ok(Self {
            executable,
            requirement,
        })
    }
}

fn installed_child(relative_path: &str) -> io::Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let host_app = executable.ancestors().nth(3).ok_or_else(denied)?;
    let helpers = host_app.parent().ok_or_else(denied)?;
    if host_app.file_name() != Some(OsStr::new(HOST_APP))
        || executable != host_app.join(HOST_EXECUTABLE)
        || helpers.file_name() != Some(OsStr::new("Helpers"))
        || helpers.parent().and_then(Path::file_name) != Some(OsStr::new("Contents"))
    {
        return Err(denied());
    }
    let expected = helpers.join(relative_path);
    if expected.canonicalize().map_err(|_| denied())? != expected {
        return Err(denied());
    }
    Ok(expected)
}

fn host_app_for_session(session: &Path) -> Option<PathBuf> {
    let helpers = session.ancestors().nth(4)?;
    if !session.is_absolute()
        || !session.ends_with(SESSION_EXECUTABLE)
        || helpers.file_name()? != "Helpers"
        || helpers.parent()?.file_name()? != "Contents"
    {
        return None;
    }
    Some(helpers.join(HOST_APP))
}

fn private_channel(inherited: OwnedFd) -> io::Result<UnixStream> {
    let fd = inherited.as_raw_fd();
    if fd < 3 {
        return Err(denied());
    }
    // Own the descriptor exactly once and prevent propagation before calling
    // into any framework. Check socket type before adopting the stream.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == -1 {
        return Err(denied());
    }
    let mut kind = 0 as libc::c_int;
    let mut length = size_of::<libc::c_int>() as libc::socklen_t;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            ptr::from_mut(&mut kind).cast(),
            &mut length,
        )
    };
    if status != 0
        || length as usize != size_of::<libc::c_int>()
        || kind != libc::SOCK_STREAM
        || unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0
        || uid != unsafe { libc::geteuid() }
    {
        return Err(denied());
    }
    let stream = UnixStream::from(inherited);
    if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
        return Err(denied());
    }
    Ok(stream)
}

#[derive(PartialEq, Eq)]
struct ParentProcess {
    pid: libc::pid_t,
    started_at: (u64, u64),
}

impl ParentProcess {
    fn current() -> io::Result<Self> {
        let pid = unsafe { libc::getppid() };
        // A standalone or reparented helper cannot request plan admission.
        if pid <= 1 {
            return Err(denied());
        }
        let info = process_info(pid)?;
        if unsafe { libc::getppid() } != pid {
            return Err(denied());
        }
        Ok(Self {
            pid,
            started_at: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        })
    }

    fn check_current(&self) -> io::Result<()> {
        if &Self::current()? != self {
            return Err(denied());
        }
        Ok(())
    }

    fn executable(&self) -> io::Result<PathBuf> {
        process_executable(self.pid)
    }
}

fn process_info(pid: libc::pid_t) -> io::Result<libc::proc_bsdinfo> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count != size {
        return Err(denied());
    }
    // proc_pidinfo filled the entire structure for the successful call.
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32
        || info.pbi_uid != unsafe { libc::geteuid() }
        || info.pbi_start_tvsec == 0
    {
        return Err(denied());
    }
    Ok(info)
}

fn process_executable(pid: libc::pid_t) -> io::Result<PathBuf> {
    let mut path = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let count = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if count <= 0 || count as usize > path.len() {
        return Err(denied());
    }
    let path = CStr::from_bytes_until_nul(&path).map_err(|_| denied())?;
    let path = PathBuf::from(OsStr::from_bytes(path.to_bytes()));
    if !path.is_absolute() {
        return Err(denied());
    }
    Ok(path)
}

fn installed_sibling_requirement(
    own_id: &str,
    sibling_id: &str,
    sibling_app: &Path,
) -> io::Result<String> {
    let mut own = ptr::null_mut();
    let own = unsafe {
        let status = SecCode::copy_self(SecCSFlags::DefaultFlags, NonNull::from(&mut own));
        adopt_code(status, own)?
    };
    success(unsafe { own.check_validity(SecCSFlags::DefaultFlags, None) })?;
    let mut own_static = ptr::null();
    let own_static = unsafe {
        let status = own.copy_static_code(SecCSFlags::DefaultFlags, NonNull::from(&mut own_static));
        adopt_code(status, own_static)?
    };
    let url = CFURL::from_directory_path(sibling_app).ok_or_else(denied)?;
    let mut sibling_static = ptr::null();
    let sibling_static = unsafe {
        let status = SecStaticCode::create_with_path(
            &url,
            SecCSFlags::DefaultFlags,
            NonNull::from(&mut sibling_static),
        );
        adopt_code(status, sibling_static)?
    };
    let own_info = signing_information(&own_static)?;
    // A failed certificate check must never fall back to package-local trust.
    // A missing team alone is insufficient: both parties must be explicitly
    // ad hoc, hardened and pinned to the same signed set of helper hashes.
    let Some(team) = own_info.get(unsafe { kSecCodeInfoTeamIdentifier }) else {
        package::require_hardened_adhoc(&own_info)?;
        let sibling_info = signing_information(&sibling_static)?;
        package::require_hardened_adhoc(&sibling_info)?;
        let binding = package::Binding::read(sibling_app)?;
        let own_requirement = parse_requirement(&binding.requirement(own_id)?)?;
        let sibling_text = binding.requirement(sibling_id)?;
        let sibling_requirement = parse_requirement(&sibling_text)?;
        let strict = SecCSFlags::from_bits_retain(kSecCSStrictValidate);
        success(unsafe { own_static.check_validity(strict, Some(&own_requirement)) })?;
        success(unsafe { own.check_validity(SecCSFlags::DefaultFlags, Some(&own_requirement)) })?;
        success(unsafe { sibling_static.check_validity(strict, Some(&sibling_requirement)) })?;
        return Ok(sibling_text);
    };
    let team = team
        .downcast::<CFString>()
        .map_err(|_| denied())?
        .to_string();
    let own_requirement = parse_requirement(&requirement_text(own_id, &team, None)?)?;
    success(unsafe { own.check_validity(SecCSFlags::DefaultFlags, Some(&own_requirement)) })?;
    let sibling_requirement = parse_requirement(&requirement_text(sibling_id, &team, None)?)?;
    success(unsafe {
        sibling_static.check_validity(
            SecCSFlags::from_bits_retain(kSecCSStrictValidate),
            Some(&sibling_requirement),
        )
    })?;
    let expected_hash = signing_information(&sibling_static)?
        .get(unsafe { kSecCodeInfoUnique })
        .and_then(|hash| hash.downcast::<CFData>().ok())
        .ok_or_else(denied)?
        .to_vec();
    // Apply the exact sibling cdhash to running code, not to a second
    // reading of the sibling's on-disk signature.
    requirement_text(sibling_id, &team, Some(&expected_hash))
}

fn guest_code(parent_pid: libc::pid_t) -> io::Result<CFRetained<SecCode>> {
    let pid = CFNumber::new_i32(parent_pid);
    let attributes =
        CFDictionary::<CFString, CFType>::from_slices(&[unsafe { kSecGuestAttributePid }], &[&pid]);
    let mut host = ptr::null_mut();
    unsafe {
        let status = SecCode::copy_guest_with_attributes(
            None,
            Some(attributes.as_opaque()),
            SecCSFlags::DefaultFlags,
            NonNull::from(&mut host),
        );
        adopt_code(status, host)
    }
}

fn success(status: i32) -> io::Result<()> {
    if status != errSecSuccess {
        return Err(denied());
    }
    Ok(())
}

// The caller supplies an out pointer returned by a Security copy/create
// function. On success it owns one retain which must be adopted once.
unsafe fn adopt_code<T: Type>(status: i32, raw: *const T) -> io::Result<CFRetained<T>> {
    success(status)?;
    let pointer = NonNull::new(raw.cast_mut()).ok_or_else(denied)?;
    Ok(unsafe { CFRetained::from_raw(pointer) })
}

fn signing_information(
    code: &SecStaticCode,
) -> io::Result<CFRetained<CFDictionary<CFString, CFType>>> {
    let mut information = ptr::null();
    unsafe {
        let status = SecCode::copy_signing_information(
            code,
            SecCSFlags::from_bits_retain(kSecCSSigningInformation),
            NonNull::from(&mut information),
        );
        // The Security signing information dictionary has CFString keys.
        adopt_code(status, information.cast::<CFDictionary<CFString, CFType>>())
    }
}

fn parse_requirement(text: &str) -> io::Result<CFRetained<SecRequirement>> {
    let expression = CFString::from_str(text);
    let mut requirement = ptr::null_mut();
    unsafe {
        let status = SecRequirement::create_with_string(
            &expression,
            SecCSFlags::DefaultFlags,
            NonNull::from(&mut requirement),
        );
        adopt_code(status, requirement)
    }
}

fn requirement_text(identifier: &str, team: &str, cdhash: Option<&[u8]>) -> io::Result<String> {
    if !matches!(identifier, HOST_ID | SESSION_ID | PANEL_ID)
        || team.len() != 10
        || !team
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        || cdhash.is_some_and(|hash| hash.len() != CDHASH_BYTES)
    {
        return Err(denied());
    }
    let mut text = format!(
        "anchor apple generic and identifier \"{identifier}\" and \
         certificate 1[field.1.2.840.113635.100.6.2.6] exists and \
         certificate leaf[field.1.2.840.113635.100.6.1.13] exists and \
         certificate leaf[subject.OU] = \"{team}\""
    );
    if let Some(hash) = cdhash {
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        text.push_str(&format!(" and cdhash H\"{hash}\""));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_is_an_exact_sibling_of_the_session_helper() {
        let helpers = Path::new("/Applications/Renamed.app/Contents/Helpers");
        assert_eq!(
            host_app_for_session(&helpers.join(SESSION_EXECUTABLE)),
            Some(helpers.join(HOST_APP))
        );
        assert!(
            host_app_for_session(&helpers.join("FreelySession").join(SESSION_EXECUTABLE)).is_none()
        );
        assert!(host_app_for_session(Path::new(SESSION_EXECUTABLE)).is_none());
    }

    #[test]
    fn developer_id_requirement_rejects_missing_or_untrusted_scope() {
        let text = requirement_text(HOST_ID, "A1B2C3D4E5", Some(&[0xab; CDHASH_BYTES])).unwrap();
        assert!(text.starts_with("anchor apple generic and identifier \"local.freely.app.host\""));
        assert!(text.contains("certificate leaf[field.1.2.840.113635.100.6.1.13] exists"));
        assert!(text.ends_with(" and cdhash H\"abababababababababababababababababababab\""));
        assert!(parse_requirement(&text).is_ok());
        assert!(requirement_text(HOST_ID, "", None).is_err());
        assert!(requirement_text(HOST_ID, "A1B2\"D4E5", None).is_err());
        assert!(requirement_text(PANEL_ID, "A1B2C3D4E5", None).is_ok());
        assert!(requirement_text("local.freely.app.other", "A1B2C3D4E5", None).is_err());
        assert!(requirement_text(HOST_ID, "A1B2C3D4E5", Some(&[0; 21])).is_err());
    }

    #[test]
    fn an_unnamed_socket_cannot_authorize_a_standalone_invocation() {
        let (_peer, endpoint) = UnixStream::pair().unwrap();
        assert!(PlanParent::authenticate(endpoint.into()).is_err());
    }
}
