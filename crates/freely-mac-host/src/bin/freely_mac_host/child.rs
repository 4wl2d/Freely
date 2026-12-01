use super::{Event, EventSender};
use freely_mac_host::local::{try_lock_file, ProcessExit};
use freely_mac_host::protocol::{read_message, write_message, GROK_BUILD_SETTINGS_LOCK_FD_ENV};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Panel,
    Session,
    ChatGptSettings,
    GrokBuildSettings,
}

impl Role {
    fn lock_path(self, runtime: &Path) -> PathBuf {
        runtime.join(match self {
            Self::Panel => "panel.lock",
            Self::Session => "session.lock",
            Self::ChatGptSettings => "chatgpt-settings.lock",
            Self::GrokBuildSettings => "grok-build-settings.lock",
        })
    }

    pub fn is_running(self, runtime: &Path) -> io::Result<bool> {
        Ok(try_lock_file(&self.lock_path(runtime))?.is_none())
    }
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
        let Some(lock) = try_lock_file(&role.lock_path(runtime))? else {
            return Ok(None);
        };
        let fd = lock.as_raw_fd();
        let mut command = Command::new(path);
        match role {
            Role::ChatGptSettings => {
                command.arg("--chatgpt-settings");
            }
            Role::GrokBuildSettings => {
                command
                    .arg("--grok-build-settings")
                    .env(GROK_BUILD_SETTINGS_LOCK_FD_ENV, fd.to_string());
            }
            Role::Panel | Role::Session => {}
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        // The helper keeps the lock even if its host dies. A replacement host
        // can wait for orphaned UI to disappear without guessing from PIDs.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        drop(lock);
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
