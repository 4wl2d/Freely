//! One same-user local control channel for the owning Windows desktop process.

use freely_storage::{DisplayShareMode, DisplayShareStore};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;
use std::{fs, mem::size_of};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS,
    GENERIC_WRITE, HANDLE, HLOCAL,
};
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
    CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_MODE, SECURITY_IDENTIFICATION,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const ENDPOINT_NAME: &str = "display-share-control-v1";
const PIPE_NAME_PREFIX: &str = r"\\.\pipe\Freely.Desktop.DisplayShare.";
const HEADER: [u8; 4] = *b"FDS\x01";
const RECEIVED: u8 = 0x06;
const NONCE_HEX_LEN: usize = 32;
pub(super) const MAX_REPLY_BYTES: usize = 512;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(3);
const COLD_SHOW_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Command {
    Status,
    Unlock,
    Show,
    HiddenIdleStatus,
}

impl Command {
    pub(super) fn frame(self) -> [u8; 5] {
        let mut frame = [0; 5];
        frame[..HEADER.len()].copy_from_slice(&HEADER);
        frame[4] = match self {
            Self::Status => 1,
            Self::Unlock => 2,
            Self::Show => 3,
            Self::HiddenIdleStatus => 4,
        };
        frame
    }

    pub(super) fn from_frame(frame: [u8; 5]) -> io::Result<Self> {
        match frame {
            [b'F', b'D', b'S', 1, 1] => Ok(Self::Status),
            [b'F', b'D', b'S', 1, 2] => Ok(Self::Unlock),
            [b'F', b'D', b'S', 1, 3] => Ok(Self::Show),
            [b'F', b'D', b'S', 1, 4] => Ok(Self::HiddenIdleStatus),
            _ => Err(invalid_frame()),
        }
    }

    fn exchange_timeout(self) -> Duration {
        if self == Self::Show {
            COLD_SHOW_TIMEOUT
        } else {
            EXCHANGE_TIMEOUT
        }
    }

    pub(super) fn deadline(self) -> Option<u64> {
        freely_desktop::scene_trace::clock_ns()
            .map(|now| now.saturating_add(self.exchange_timeout().as_nanos() as u64))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    WindowVisible,
    PresentationDraining,
    DialogOpen,
    AwaitingShow,
    StorageUnavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Status {
    pub active: bool,
    pub ready: bool,
    pub mode: DisplayShareMode,
    pub reason: Option<Reason>,
    pub visible_windows: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_idle: Option<HiddenIdleStatus>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HiddenIdleStatus {
    pub owner_pid: u32,
    pub capture_end_tick: Option<u64>,
    pub hide_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ControlFailure {
    Busy,
    Unavailable,
    Rejected,
}

pub(super) type Reply = Result<Status, ControlFailure>;

pub(super) struct ControlRequest {
    pub command: Command,
    pub reply: oneshot::Sender<Reply>,
    pub deadline_ns: Option<u64>,
}

impl ControlRequest {
    pub(super) fn pending(&self) -> bool {
        !self.reply.is_closed()
            && self.deadline_ns.is_none_or(|deadline| {
                freely_desktop::scene_trace::clock_ns().is_some_and(|now| now < deadline)
            })
    }
}

pub(super) struct DisplayShareControl {
    listener: JoinHandle<()>,
    // The endpoint is withdrawn before the owner field releases its lock.
    _publication: PublishedEndpoint,
    owner: DisplayShareStore,
}

impl DisplayShareControl {
    pub(super) fn bind(
        directory: &Path,
        owner: DisplayShareStore,
        runtime: &Handle,
    ) -> io::Result<(Self, mpsc::Receiver<ControlRequest>)> {
        let directory = checked_directory(directory)?;
        let nonce = random_nonce()?;
        let sid = current_user_sid()?;
        let descriptor = UserOnlyDescriptor::new(&sid)?;
        let mut attributes = descriptor.attributes();
        let _entered = runtime.enter();
        let pipe = create_same_user_pipe(&pipe_name(&nonce), &mut attributes)
            .map_err(|_| unavailable())?;
        let publication = PublishedEndpoint::publish(&directory, nonce, sid, &attributes)?;
        let (commands, receive) = mpsc::channel(1);
        let listener = runtime.spawn(serve(pipe, commands));
        Ok((
            Self {
                listener,
                _publication: publication,
                owner,
            },
            receive,
        ))
    }

    pub(super) fn store(&self) -> &DisplayShareStore {
        &self.owner
    }

    pub(super) fn store_mut(&mut self) -> &mut DisplayShareStore {
        &mut self.owner
    }
}

// Private panel bootstrap shares the same SID-restricted kernel ACL as the
// public control pipe. It has no published endpoint or public commands.
pub(super) fn private_panel_listener(name: &str) -> io::Result<NamedPipeServer> {
    let sid = current_user_sid()?;
    let descriptor = UserOnlyDescriptor::new(&sid)?;
    create_same_user_pipe(name, &mut descriptor.attributes())
}

fn create_same_user_pipe(
    name: &str,
    attributes: &mut SECURITY_ATTRIBUTES,
) -> io::Result<NamedPipeServer> {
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
                (attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )
    }
}

pub(super) fn private_panel_client(name: &str) -> io::Result<NamedPipeClient> {
    let sid = current_user_sid()?;
    let pipe = ClientOptions::new()
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(name)?;
    check_same_user_owner(HANDLE(pipe.as_raw_handle()), &sid)?;
    Ok(pipe)
}

impl Drop for DisplayShareControl {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

async fn serve(mut pipe: NamedPipeServer, commands: mpsc::Sender<ControlRequest>) {
    loop {
        let connected = tokio::select! {
            _ = commands.closed() => break,
            connected = pipe.connect() => connected,
        };
        match connected {
            Ok(()) => {
                let mut frame = [0; 5];
                if let Ok(Ok(_)) =
                    tokio::time::timeout(EXCHANGE_TIMEOUT, pipe.read_exact(&mut frame)).await
                {
                    if let Ok(command) = Command::from_frame(frame) {
                        let _ = tokio::time::timeout(
                            command.exchange_timeout(),
                            dispatch(&mut pipe, &commands, command),
                        )
                        .await;
                    }
                }
            }
            Err(error) if error.raw_os_error() == Some(ERROR_NO_DATA.0 as i32) => {}
            Err(_) => break,
        }
        if pipe
            .disconnect()
            .is_err_and(|error| error.raw_os_error() != Some(ERROR_PIPE_NOT_CONNECTED.0 as i32))
        {
            break;
        }
    }
}

async fn dispatch(
    pipe: &mut NamedPipeServer,
    commands: &mpsc::Sender<ControlRequest>,
    command: Command,
) -> io::Result<()> {
    let (reply, replied) = oneshot::channel();
    let reply = match commands.try_send(ControlRequest {
        command,
        reply,
        deadline_ns: command.deadline(),
    }) {
        Ok(()) => {
            let mut extra = [0];
            tokio::select! {
                biased;
                // Additional command data is never processed. Release the reply
                // waiter as soon as a peer disconnects or violates framing.
                _ = pipe.read(&mut extra) => return Err(invalid_frame()),
                value = replied => value.unwrap_or(Err(ControlFailure::Unavailable)),
            }
        }
        Err(mpsc::error::TrySendError::Full(_)) => Err(ControlFailure::Busy),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(ControlFailure::Unavailable),
    };
    let encoded = serde_json::to_vec(&reply).map_err(|_| invalid_frame())?;
    if encoded.is_empty() || encoded.len() > MAX_REPLY_BYTES {
        return Err(invalid_frame());
    }
    pipe.write_all(&(encoded.len() as u16).to_le_bytes())
        .await?;
    pipe.write_all(&encoded).await?;
    // Tokio's named pipe flush is immediate and DisconnectNamedPipe discards
    // unread bytes. Keep the single connection alive until consumption or timeout.
    if pipe.read_u8().await? != RECEIVED {
        return Err(invalid_frame());
    }
    Ok(())
}

/// Use only from a Tokio runtime with I/O and time enabled. Transport errors
/// are redacted and no command is replayed after an uncertain write or reply.
pub(super) async fn request(directory: &Path, command: Command) -> io::Result<Reply> {
    let directory = checked_directory(directory)?;
    let sid = current_user_sid()?;
    let nonce = read_endpoint(&directory.join(ENDPOINT_NAME), &sid)?;
    let mut pipe = ClientOptions::new()
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(pipe_name(&nonce))
        .map_err(|error| {
            if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) {
                io::Error::new(io::ErrorKind::WouldBlock, "Freely display control is busy.")
            } else {
                unavailable()
            }
        })?;
    check_same_user_owner(HANDLE(pipe.as_raw_handle()), &sid)?;
    tokio::time::timeout(command.exchange_timeout(), async {
        pipe.write_all(&command.frame())
            .await
            .map_err(|_| unavailable())?;
        let length = usize::from(pipe.read_u16_le().await.map_err(|_| unavailable())?);
        if length == 0 || length > MAX_REPLY_BYTES {
            return Err(invalid_frame());
        }
        let mut encoded = [0; MAX_REPLY_BYTES];
        pipe.read_exact(&mut encoded[..length])
            .await
            .map_err(|_| unavailable())?;
        let reply = serde_json::from_slice(&encoded[..length]).map_err(|_| invalid_frame())?;
        // A complete verified response is authoritative even if the peer closes
        // before receiving the consumption receipt.
        let _ = pipe.try_write(&[RECEIVED]);
        Ok(reply)
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Freely display control timed out."))?
}

struct PublishedEndpoint {
    path: PathBuf,
    nonce: String,
    sid: String,
}

impl PublishedEndpoint {
    fn publish(
        directory: &Path,
        nonce: String,
        sid: String,
        attributes: &SECURITY_ATTRIBUTES,
    ) -> io::Result<Self> {
        let path = directory.join(ENDPOINT_NAME);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !regular_local_file(&metadata) => return Err(unavailable()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(unavailable()),
            _ => {}
        }
        let staging = directory.join(format!(".{ENDPOINT_NAME}-{nonce}.tmp"));
        let wide = wide_path(&staging)?;
        // CREATE_NEW rejects an existing object. The ACL is installed before the
        // token is written so inheritance never opens a visibility window.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                Some(attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|_| unavailable())?;
        // CreateFileW returned an owned, non-inheritable handle.
        let mut file = unsafe { fs::File::from_raw_handle(handle.0) };
        let written = file
            .write_all(nonce.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        if written.and_then(|()| fs::rename(&staging, &path)).is_err() {
            let _ = fs::remove_file(staging);
            return Err(unavailable());
        }
        Ok(Self { path, nonce, sid })
    }
}

impl Drop for PublishedEndpoint {
    fn drop(&mut self) {
        if read_endpoint(&self.path, &self.sid).is_ok_and(|nonce| nonce == self.nonce) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn checked_directory(directory: &Path) -> io::Result<PathBuf> {
    if !local_disk_path(directory)
        || directory
            .components()
            .any(|part| part == Component::ParentDir)
    {
        return Err(unavailable());
    }
    let ancestors = directory.ancestors().collect::<Vec<_>>();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor).map_err(|_| unavailable())?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(unavailable());
        }
    }
    let directory = fs::canonicalize(directory).map_err(|_| unavailable())?;
    if !local_disk_path(&directory) {
        return Err(unavailable());
    }
    Ok(directory)
}

fn local_disk_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
}

fn regular_local_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn read_endpoint(path: &Path, sid: &str) -> io::Result<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(path)
        .map_err(|_| unavailable())?;
    if !regular_local_file(&file.metadata().map_err(|_| unavailable())?) {
        return Err(unavailable());
    }
    check_same_user_owner(HANDLE(file.as_raw_handle()), sid)?;
    let mut bytes = Vec::with_capacity(NONCE_HEX_LEN + 1);
    file.take((NONCE_HEX_LEN + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if !valid_nonce(&bytes) {
        return Err(unavailable());
    }
    String::from_utf8(bytes).map_err(|_| unavailable())
}

pub(super) fn valid_nonce(bytes: &[u8]) -> bool {
    bytes.len() == NONCE_HEX_LEN
        && bytes
            .iter()
            .all(|&value| value.is_ascii_digit() || matches!(value, b'a'..=b'f'))
}

fn pipe_name(nonce: &str) -> String {
    format!("{PIPE_NAME_PREFIX}{nonce}")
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

fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(unavailable());
    }
    wide.push(0);
    Ok(wide)
}

fn check_same_user_owner(handle: HANDLE, current_sid: &str) -> io::Result<()> {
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

fn current_user_sid() -> io::Result<String> {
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

struct UserOnlyDescriptor {
    allocation: LocalAllocation,
}

impl UserOnlyDescriptor {
    fn new(sid: &str) -> io::Result<Self> {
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
        "The live Freely display control is unavailable.",
    )
}

fn invalid_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid Freely display control message.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_closed_to_one_version_and_known_commands() {
        for command in [
            Command::Status,
            Command::Unlock,
            Command::Show,
            Command::HiddenIdleStatus,
        ] {
            assert_eq!(Command::from_frame(command.frame()).unwrap(), command);
        }
        assert!(Command::from_frame(*b"FDS\x02\x03").is_err());
        assert!(Command::from_frame(*b"FDS\x01\x05").is_err());
    }

    #[test]
    fn endpoint_file_cannot_supply_a_pipe_path_or_alternate_namespace() {
        assert!(valid_nonce(b"0123456789abcdef0123456789abcdef"));
        assert!(!valid_nonce(b"0123456789ABCDEF0123456789ABCDEF"));
        assert!(!valid_nonce(b"0123456789abcdef0123456789abcde\\"));
        assert!(!valid_nonce(b"0123456789abcdef0123456789abcdef\n"));
    }
}
