//! Local named pipes shared by the resident host, GPUI panel, meeting and Plan relay.
//! Restrict endpoints to the current Windows identity. Each private protocol
//! authenticates its exact peer process before exchanging privileged messages.

use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, GENERIC_WRITE, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE, SECURITY_IDENTIFICATION,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) const NONCE_HEX_LEN: usize = 32;

pub(super) fn valid_nonce(bytes: &[u8]) -> bool {
    bytes.len() == NONCE_HEX_LEN
        && bytes
            .iter()
            .all(|&value| value.is_ascii_digit() || matches!(value, b'a'..=b'f'))
}

pub(super) fn random_nonce() -> io::Result<String> {
    let mut entropy = [0_u8; NONCE_HEX_LEN / 2];
    // The system provider fills exactly the live byte buffer.
    let status = unsafe { BCryptGenRandom(None, &mut entropy, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.0 < 0 {
        return Err(unavailable());
    }
    let mut nonce = String::with_capacity(NONCE_HEX_LEN);
    for byte in entropy {
        write!(nonce, "{byte:02x}").map_err(|_| unavailable())?;
    }
    Ok(nonce)
}

pub(super) fn private_panel_listener(name: &str) -> io::Result<NamedPipeServer> {
    PipeOwner::current()?.listen(name)
}

pub(super) fn private_panel_client(name: &str) -> io::Result<NamedPipeClient> {
    connect_for_owner(name, &current_user_sid()?)
}

pub(super) fn connect_for_owner(name: &str, sid: &str) -> io::Result<NamedPipeClient> {
    let pipe = ClientOptions::new()
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(name)?;
    check_same_user_owner(HANDLE(pipe.as_raw_handle()), sid)?;
    Ok(pipe)
}

/// Keep the SID and its ACL together until both the listener and any endpoint
/// publication have been created. The descriptor pointer never escapes this type.
pub(super) struct PipeOwner {
    sid: String,
    allocation: LocalAllocation,
}

impl PipeOwner {
    pub(super) fn current() -> io::Result<Self> {
        let sid = current_user_sid()?;
        let sddl = format!("O:{sid}D:P(A;;GA;;;{sid})");
        let wide = sddl.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SDDL contains only the current Windows token's own SID.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(|_| unavailable())?;
        Ok(Self {
            sid,
            allocation: LocalAllocation(HLOCAL(descriptor.0)),
        })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.allocation.address(),
            ..Default::default()
        }
    }

    pub(super) fn sid(&self) -> &str {
        &self.sid
    }

    pub(super) fn listen(&self, name: &str) -> io::Result<NamedPipeServer> {
        let mut attributes = self.attributes();
        // The descriptor and non-inheritable SECURITY_ATTRIBUTES live through
        // creation. Tokio registers the resulting overlapped handle with IOCP.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .max_instances(1)
                .reject_remote_clients(true)
                .in_buffer_size(1024)
                .out_buffer_size(1024)
                .create_with_security_attributes_raw(
                    name,
                    (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
                )
        }
    }

    pub(super) fn create_endpoint(&self, staging: &Path) -> io::Result<File> {
        let wide = wide_path(staging)?;
        // CREATE_NEW rejects an existing object. The ACL is installed before the
        // token is written so inheritance never opens a visibility window.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                Some(&self.attributes()),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|_| unavailable())?;
        // CreateFileW returned an owned, non-inheritable handle.
        Ok(unsafe { File::from_raw_handle(handle.0) })
    }
}

fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(unavailable());
    }
    wide.push(0);
    Ok(wide)
}

pub(super) fn check_same_user_owner(handle: HANDLE, current_sid: &str) -> io::Result<()> {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // The live file or pipe handle includes READ_CONTROL via GENERIC_READ.
    // The returned owner SID is valid while its descriptor is retained.
    let result = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    if result != ERROR_SUCCESS {
        return Err(unavailable());
    }
    let _descriptor = LocalAllocation(HLOCAL(descriptor.0));
    if sid_string(owner)? == current_sid {
        Ok(())
    } else {
        Err(unavailable())
    }
}

pub(super) fn current_user_sid() -> io::Result<String> {
    let mut token = HANDLE::default();
    // OpenProcessToken initializes an owned token handle for this process.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|_| unavailable())?;
    let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    const SID_WORDS: usize =
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>());
    let mut buffer = [0_usize; SID_WORDS];
    let mut size = 0;
    // The aligned stack buffer fits the token user struct and maximum native SID.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[usize; SID_WORDS]>() as u32,
            &mut size,
        )
    }
    .map_err(|_| unavailable())?;
    if size < size_of::<TOKEN_USER>() as u32 {
        return Err(unavailable());
    }
    // On success, TOKEN_USER and its SID remain live in the same buffer.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

fn sid_string(value: PSID) -> io::Result<String> {
    if value.is_invalid() {
        return Err(unavailable());
    }
    let mut sid = PWSTR::null();
    unsafe { ConvertSidToStringSidW(value, &mut sid) }.map_err(|_| unavailable())?;
    let _allocation = LocalAllocation(HLOCAL(sid.0.cast()));
    // Win32 returned a null-terminated owned string.
    unsafe { sid.to_string() }.map_err(|_| unavailable())
}

struct LocalAllocation(HLOCAL);

impl LocalAllocation {
    fn address(&self) -> *mut std::ffi::c_void {
        self.0 .0
    }
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SID strings and security descriptors use LocalAlloc ownership.
        unsafe { LocalFree(Some(self.0)) };
    }
}

fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "The Windows owner connection is unavailable.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_nonces_are_valid_and_independent() {
        let first = random_nonce().unwrap();
        let next = random_nonce().unwrap();
        assert!(valid_nonce(first.as_bytes()) && valid_nonce(next.as_bytes()));
        assert_ne!(first, next);
    }

    #[test]
    fn endpoint_file_cannot_supply_a_pipe_path_or_alternate_namespace() {
        assert!(valid_nonce(b"0123456789abcdef0123456789abcdef"));
        assert!(!valid_nonce(b"0123456789ABCDEF0123456789ABCDEF"));
        assert!(!valid_nonce(b"0123456789abcdef0123456789abcde\\"));
        assert!(!valid_nonce(b"0123456789abcdef0123456789abcdef\n"));
    }
}
