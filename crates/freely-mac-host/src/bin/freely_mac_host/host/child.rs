use super::{Event, EventSender};
use freely_mac_host::local::{try_lock_file, ProcessExit, DESKTOP_RELEASE, SESSION_LOCK_FD_ENV};
use freely_mac_host::protocol::{read_message, write_message, GROK_BUILD_SETTINGS_LOCK_FD_ENV};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, BufReader};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

pub(super) mod plan_owner;

pub use freely_mac_host::local::HelperRole as Role;

/// Make the selected owned descriptors inheritable for this exec. Callers open
/// them with close-on-exec set. The parent releases its copies on either result.
fn spawn_with_inherited_fds<const N: usize>(
    mut command: Command,
    inherited: [OwnedFd; N],
) -> io::Result<Child> {
    let descriptors = inherited
        .each_ref()
        .map(|descriptor| descriptor.as_raw_fd());
    if descriptors.iter().any(|descriptor| *descriptor < 3) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Freely helper descriptors must not overlap stdio",
        ));
    }
    // The closure borrows only raw numbers in the forked child. The owned
    // descriptors remain live in the parent until spawn has returned.
    unsafe {
        command.pre_exec(move || {
            for descriptor in descriptors {
                let flags = libc::fcntl(descriptor, libc::F_GETFD);
                if flags == -1
                    || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let result = command.spawn();
    drop(inherited);
    result
}

/// Helper shutdown is idempotent. A later request to quit or conceal the app
/// can shorten an existing deadline but can never extend it.
pub(super) struct Shutdown {
    until: Instant,
    sent: bool,
    forced: bool,
}

impl Shutdown {
    pub(super) fn new(timeout: Duration) -> Self {
        Self {
            until: Instant::now() + timeout,
            sent: false,
            forced: false,
        }
    }

    pub(super) fn request(slot: &mut Option<Self>, timeout: Duration) {
        let next = Self::new(timeout);
        if let Some(active) = slot {
            active.until = active.until.min(next.until);
        } else {
            *slot = Some(next);
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.forced).then_some(self.until)
    }

    pub(super) fn forced(&self) -> bool {
        self.forced
    }

    pub(super) fn sent(&self) -> bool {
        self.sent
    }

    pub(super) fn advance<C: Serialize + Send + 'static>(
        &mut self,
        helper: &mut Helper<C>,
        command: C,
    ) {
        if self.forced {
            return;
        }
        if Instant::now() >= self.until {
            // Only the exact child's owned handle may be terminated. Reaping
            // still gates the launch of its successor.
            self.forced = true;
            if let Err(error) = helper.kill() {
                eprintln!("Freely helper termination: {error}");
            }
        } else if !self.sent {
            self.sent = helper.try_send(command) != Delivery::Full;
        }
    }
}

/// Only a full queue should be retried. A closed queue belongs to a retiring
/// process. A queued command is still awaiting the helper's acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(super) enum Delivery {
    Queued,
    Full,
    Closed,
}

const COMMAND_QUEUE_CAPACITY: usize = 4;

// A meeting can exit before its Plan owner confirms retirement. Preserve the
// receipt across polls and never send a signal after the child was reaped.
enum ChildState {
    Owned(Child),
    Reaped(ProcessExit),
}

pub struct Helper<C> {
    child: ChildState,
    writer: SyncSender<C>,
    pub drained: bool,
}

impl<C: Serialize + Send + 'static> Helper<C> {
    #[cfg(test)]
    pub(super) fn fixture() -> (Self, mpsc::Receiver<C>) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT_PID: AtomicU32 = AtomicU32::new(1);
        // Control both the queue and the moment the reader finishes. A new
        // subprocess here could inherit unrelated tests' locks before exec.
        let (writer, messages) = mpsc::sync_channel(COMMAND_QUEUE_CAPACITY);
        (
            Self {
                child: ChildState::Reaped(ProcessExit {
                    pid: NEXT_PID.fetch_add(1, Ordering::Relaxed),
                    code: Some(0),
                    signal: None,
                }),
                writer,
                drained: false,
            },
            messages,
        )
    }

    pub fn spawn<E: DeserializeOwned + 'static>(
        path: &Path,
        runtime: &Path,
        role: Role,
        main: &EventSender,
        event: fn(u32, E) -> Event,
    ) -> io::Result<Option<Self>> {
        Self::spawn_with_endpoint(path, runtime, role, main, event, None)
    }

    pub fn spawn_plan_session<E: DeserializeOwned + 'static>(
        path: &Path,
        runtime: &Path,
        main: &EventSender,
        event: fn(u32, E) -> Event,
        data: UnixStream,
    ) -> io::Result<Option<Self>> {
        Self::spawn_with_endpoint(path, runtime, Role::Session, main, event, Some(data.into()))
    }

    fn spawn_with_endpoint<E: DeserializeOwned + 'static>(
        path: &Path,
        runtime: &Path,
        role: Role,
        main: &EventSender,
        event: fn(u32, E) -> Event,
        data: Option<OwnedFd>,
    ) -> io::Result<Option<Self>> {
        let Some(lock) = try_lock_file(&role.lock_path(runtime))? else {
            return Ok(None);
        };
        let fd = lock.as_raw_fd();
        let mut command = Command::new(path);
        // Only the dedicated launcher can supply the private role capability.
        command
            .env_remove(freely_mac_host::plan_owner::INHERITED_FDS)
            .env_remove(freely_mac_host::plan_owner::SESSION_FD);
        match role {
            Role::ChatGptSettings => {
                command.arg("--chatgpt-settings");
            }
            Role::GrokBuildSettings => {
                command
                    .arg("--grok-build-settings")
                    .env(GROK_BUILD_SETTINGS_LOCK_FD_ENV, fd.to_string());
            }
            Role::Session if DESKTOP_RELEASE => {
                command.env(SESSION_LOCK_FD_ENV, fd.to_string());
            }
            Role::Panel | Role::Session => {}
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        // The helper keeps the lock even if its host dies. A replacement host
        // can wait for orphaned UI to disappear without guessing from PIDs.
        let mut child = if let Some(data) = data {
            command.env(
                freely_mac_host::plan_owner::SESSION_FD,
                data.as_raw_fd().to_string(),
            );
            spawn_plan_child(command, [lock.into(), data])?
        } else if matches!(role, Role::ChatGptSettings) {
            spawn_plan_child(command, [lock.into()])?
        } else {
            spawn_with_inherited_fds(command, [lock.into()])?
        };
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (writer, messages) = mpsc::sync_channel(COMMAND_QUEUE_CAPACITY);
        let wake = main.wake.clone();
        thread::spawn(move || {
            for message in messages {
                let result = write_message(&mut stdin, &message);
                wake.signal();
                if let Err(error) = result {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("{role:?} IPC write failed: {error}");
                    }
                    break;
                }
            }
        });

        let main = main.clone();
        thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match read_message(&mut stdout) {
                    Ok(Some(message)) => {
                        if main.send(event(pid, message)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        if matches!(role, Role::ChatGptSettings | Role::GrokBuildSettings) {
                            eprintln!("{role:?} reply could not be read");
                        } else {
                            eprintln!("{role:?} IPC read failed: {error}");
                        }
                        break;
                    }
                }
            }
            let _ = main.send(Event::Drained(role, pid));
        });
        Ok(Some(Self {
            child: ChildState::Owned(child),
            writer,
            drained: false,
        }))
    }

    pub fn pid(&self) -> u32 {
        match &self.child {
            ChildState::Owned(child) => child.id(),
            ChildState::Reaped(exit) => exit.pid,
        }
    }

    pub(super) fn try_send(&self, event: C) -> Delivery {
        match self.writer.try_send(event) {
            Ok(()) => Delivery::Queued,
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Closed,
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
        if !self.drained {
            return Ok(None);
        }
        let child = match &mut self.child {
            ChildState::Owned(child) => child,
            ChildState::Reaped(exit) => return Ok(Some(exit.clone())),
        };
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        let exit = ProcessExit {
            pid: child.id(),
            code: status.code(),
            signal: status.signal(),
        };
        self.child = ChildState::Reaped(exit.clone());
        Ok(Some(exit))
    }

    pub fn kill(&mut self) -> io::Result<()> {
        match &mut self.child {
            ChildState::Owned(child) => child.kill(),
            ChildState::Reaped(_) => Ok(()),
        }
    }
}

#[cfg(feature = "desktop-release")]
fn spawn_plan_child<const N: usize>(
    command: Command,
    descriptors: [OwnedFd; N],
) -> io::Result<Child> {
    let expected = freely_llm::macos_plan_admission::PlanChild::session()?;
    if Path::new(command.get_program()) != expected.executable() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut child = spawn_with_inherited_fds(command, descriptors)?;
    if let Err(error) = expected.verify(child.id()) {
        // The exact child has not received any control or been admitted.
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}

#[cfg(not(feature = "desktop-release"))]
fn spawn_plan_child<const N: usize>(_: Command, _: [OwnedFd; N]) -> io::Result<Child> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Plan requires Freely Desktop",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::net::UnixStream;

    const CONTROL_FD: &str = "FREELY_TEST_INHERITED_CONTROL_FD";
    const LIFETIME_FD: &str = "FREELY_TEST_INHERITED_LIFETIME_FD";
    const IO_TIMEOUT: Duration = Duration::from_secs(5);

    // On macOS the system's _notify_fork_child can abort before pre_exec
    // when another test is initializing Foundation. Re-exec just this case
    // with a normal Command (posix_spawn), then exercise the real fd transfer
    // in a process without competing GUI tests.
    fn in_fork_fixture(name: &str) -> bool {
        const CASE: &str = "FREELY_TEST_FORK_CASE";
        if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(name)) {
            return true;
        }
        let test = format!("host::child::tests::{name}");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &test,
                "--test-threads=1",
                "--color=never",
                "--format=pretty",
            ])
            .env(CASE, name)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated {test}: {output:?}"
        );
        false
    }

    struct FixtureChild(Child);

    impl Drop for FixtureChild {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn fixture_socket(variable: &str) -> UnixStream {
        let descriptor: RawFd = std::env::var(variable).unwrap().parse().unwrap();
        assert!(descriptor >= 3);
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC == 0);
        let stream = unsafe { UnixStream::from_raw_fd(descriptor) };
        assert!(stream.local_addr().unwrap().is_unnamed());
        assert!(stream.peer_addr().unwrap().is_unnamed());
        assert_eq!(
            unsafe { libc::fcntl(descriptor, libc::F_SETFD, flags | libc::FD_CLOEXEC) },
            0
        );
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream
    }

    #[test]
    fn inherited_descriptor_fixture() {
        if std::env::var_os(CONTROL_FD).is_none() {
            return;
        }
        let mut control = fixture_socket(CONTROL_FD);
        let mut lifetime = fixture_socket(LIFETIME_FD);
        control.write_all(b"ready").unwrap();
        let mut byte = [0; 1];
        assert_eq!(lifetime.read(&mut byte).unwrap(), 0);
        control.write_all(b"closed").unwrap();
    }

    #[test]
    fn only_selected_socket_ends_survive_exec() {
        if !in_fork_fixture("only_selected_socket_ends_survive_exec") {
            return;
        }
        let (mut control, child_control) = UnixStream::pair().unwrap();
        let (lifetime, child_lifetime) = UnixStream::pair().unwrap();
        let (mut unlisted_peer, unlisted) = UnixStream::pair().unwrap();
        control.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        unlisted_peer.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("host::child::tests::inherited_descriptor_fixture")
            .env(CONTROL_FD, child_control.as_raw_fd().to_string())
            .env(LIFETIME_FD, child_lifetime.as_raw_fd().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let mut child = FixtureChild(
            spawn_with_inherited_fds(command, [child_control.into(), child_lifetime.into()])
                .unwrap(),
        );
        let mut ready = [0; 5];
        control.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready");

        // The child is still waiting for the explicit lifetime close, so
        // EOF on the unlisted socket proves that exec did not retain its end.
        drop(unlisted);
        let mut byte = [0; 1];
        assert_eq!(unlisted_peer.read(&mut byte).unwrap(), 0);
        drop(lifetime);
        let mut closed = [0; 6];
        control.read_exact(&mut closed).unwrap();
        assert_eq!(&closed, b"closed");
        assert_eq!(control.read(&mut byte).unwrap(), 0);
        assert!(child.0.wait().unwrap().success());
    }

    #[test]
    fn a_failed_spawn_releases_transferred_descriptors() {
        if !in_fork_fixture("a_failed_spawn_releases_transferred_descriptors") {
            return;
        }
        let (mut peer, selected) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        // The test executable is a file, so this path cannot refer to a child.
        let nonexistent = std::env::current_exe().unwrap().join("not-a-child");
        assert!(spawn_with_inherited_fds(Command::new(nonexistent), [selected.into()]).is_err());
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
    }
}
