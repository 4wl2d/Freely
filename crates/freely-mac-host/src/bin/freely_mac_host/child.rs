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

#[path = "plan_owner.rs"]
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

pub struct Helper<C> {
    child: Child,
    writer: SyncSender<C>,
    pub drained: bool,
}

impl<C: Serialize + Send + 'static> Helper<C> {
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
            let mut child = spawn_with_inherited_fds(command, [lock.into(), data])?;
            verify_plan_child(&mut child)?;
            child
        } else {
            spawn_with_inherited_fds(command, [lock.into()])?
        };
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (writer, messages) = mpsc::sync_channel(4);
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
            child,
            writer,
            drained: false,
        }))
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn send(&self, event: C) -> io::Result<bool> {
        match self.writer.try_send(event) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
        if !self.drained {
            return Ok(None);
        }
        let pid = self.pid();
        Ok(self.child.try_wait()?.map(|exit| ProcessExit {
            pid,
            code: exit.code(),
            signal: exit.signal(),
        }))
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }
}

fn verify_plan_child(child: &mut Child) -> io::Result<()> {
    #[cfg(feature = "desktop-release")]
    let proof = freely_llm::macos_plan_admission::verify_plan_owner_child(child.id());
    #[cfg(not(feature = "desktop-release"))]
    let proof = Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Plan requires Freely Desktop",
    ));
    if proof.is_err() {
        // The exact child has not received any control or been admitted.
        let _ = child.kill();
        let _ = child.wait();
    }
    proof
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const CONTROL_FD: &str = "FREELY_TEST_INHERITED_CONTROL_FD";
    const LIFETIME_FD: &str = "FREELY_TEST_INHERITED_LIFETIME_FD";
    const IO_TIMEOUT: Duration = Duration::from_secs(5);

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
        let (mut peer, selected) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        // The test executable is a file, so this path cannot refer to a child.
        let nonexistent = std::env::current_exe().unwrap().join("not-a-child");
        assert!(spawn_with_inherited_fds(Command::new(nonexistent), [selected.into()]).is_err());
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
    }
}
