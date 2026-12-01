use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError, VerifiedGrokBuildModel};
use freely_llm::{GrokBuildError, LlmError};
use freely_mac_host::local::{application_directory, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    read_message, write_message, GrokBuildSettingsCommand as Command,
    GrokBuildSettingsEvent as Event, GrokBuildSettingsFailure as Failure,
    GrokBuildSettingsInput as Input, GrokBuildSettingsOutput as Output,
    GROK_BUILD_SETTINGS_LOCK_FD_ENV,
};
use freely_storage::{DesktopSettingsStore, GrokBuildAnswerSettings};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

enum Reply {
    Finished(Event),
    Prepared(Change),
}

enum Change {
    Selection(DesktopGrokBuild, Box<VerifiedGrokBuildModel>),
    Disconnect(GrokBuildAnswerSettings),
}

pub(super) fn run() -> anyhow::Result<()> {
    protect_host_lock()?;
    let mut output = io::stdout().lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (sender, commands) = mpsc::channel(4);
    std::thread::Builder::new()
        .name("freely-grok-build-settings-input".into())
        .spawn(move || {
            let mut input = BufReader::new(io::stdin().lock());
            while let Ok(Some(command)) = read_message(&mut input) {
                if sender.blocking_send(command).is_err() {
                    return;
                }
            }
        })?;
    let result = match application_directory() {
        Ok(directory) if DESKTOP_RELEASE => {
            runtime.block_on(serve(directory, commands, &mut output))
        }
        _ => finish(&mut output, Err(Failure::Unavailable)),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => anyhow::bail!("Grok Build settings channel failed"),
    }
}

fn protect_host_lock() -> anyhow::Result<()> {
    let Ok(fd) = std::env::var(GROK_BUILD_SETTINGS_LOCK_FD_ENV) else {
        return Ok(());
    };
    let fd = fd
        .parse::<std::os::fd::RawFd>()
        .ok()
        .filter(|fd| *fd >= 3)
        .ok_or_else(|| anyhow::anyhow!("Grok Build settings lock is invalid"))?;
    // Keep the host lock with FreelySession and out of the CLI/browser processes.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    anyhow::ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == 0,
        "Grok Build settings lock is unavailable"
    );
    Ok(())
}

async fn serve(
    directory: PathBuf,
    mut commands: mpsc::Receiver<Input>,
    output: &mut impl Write,
) -> io::Result<()> {
    let Some(Input::Request(command)) = commands.recv().await else {
        return Ok(());
    };
    let result = tokio::select! {
        biased;
        _ = commands.recv() => return Ok(()),
        result = execute(&directory, command) => result,
    };
    match result {
        Ok(Reply::Prepared(change)) => {
            write_message(output, &Output::Prepared)?;
            if matches!(commands.recv().await, Some(Input::Commit))
                && matches!(commands.try_recv(), Err(mpsc::error::TryRecvError::Empty))
            {
                finish(output, change.commit(directory).map_err(failure))?;
            }
            Ok(())
        }
        Ok(Reply::Finished(event)) => finish(output, Ok(event)),
        Err(error) => finish(output, Err(failure(error))),
    }
}

async fn execute(directory: &Path, command: Command) -> Result<Reply, DesktopGrokBuildError> {
    match command {
        Command::SignIn | Command::Catalog => {
            let owner = DesktopGrokBuild::installed(directory.to_path_buf())?;
            let models = if matches!(command, Command::SignIn) {
                owner.sign_in().await?
            } else {
                owner.models().await?
            };
            Ok(Reply::Finished(Event::Catalog { models }))
        }
        Command::Verify { model } => {
            let owner = DesktopGrokBuild::installed(directory.to_path_buf())?;
            let proof = owner.verify_model(&model).await?;
            Ok(Reply::Prepared(Change::Selection(owner, Box::new(proof))))
        }
        Command::Disconnect { expected } => Ok(Reply::Prepared(Change::Disconnect(expected))),
    }
}

impl Change {
    fn commit(self, directory: PathBuf) -> Result<Event, DesktopGrokBuildError> {
        match self {
            Self::Selection(owner, proof) => {
                let committed = owner.commit_verified_model(*proof)?;
                let saved = committed
                    .settings
                    .grok_build_answer
                    .ok_or(DesktopGrokBuildError::ReloadRequired)?;
                Ok(Event::Selected {
                    saved,
                    retired_api_answer: committed.retired_api,
                    retired_custom_answer: committed.retired_custom,
                })
            }
            Self::Disconnect(expected) => {
                DesktopGrokBuild::disconnect_saved(
                    &DesktopSettingsStore::new(directory),
                    &expected,
                )?;
                Ok(Event::Disconnected)
            }
        }
    }
}

fn finish(output: &mut impl Write, result: Result<Event, Failure>) -> io::Result<()> {
    let event = result.unwrap_or_else(Event::Failed);
    write_message(output, &Output::Finished(event))
}

fn failure(error: DesktopGrokBuildError) -> Failure {
    match error {
        DesktopGrokBuildError::Connection(error)
        | DesktopGrokBuildError::Response(LlmError::GrokBuild(error)) => match error {
            GrokBuildError::NotInstalled => Failure::NotInstalled,
            GrokBuildError::SignInRequired => Failure::SignInRequired,
            GrokBuildError::SignInFailed => Failure::SignInFailed,
            GrokBuildError::ModelUnavailable => Failure::ModelUnavailable,
            GrokBuildError::IncompatibleRuntime | GrokBuildError::InvalidResponse => {
                Failure::IncompatibleRuntime
            }
            GrokBuildError::TimedOut => Failure::TimedOut,
            GrokBuildError::RequestFailed | GrokBuildError::OutputTooLarge => Failure::Rejected,
        },
        DesktopGrokBuildError::SelectionChanged => Failure::SelectionChanged,
        DesktopGrokBuildError::ReloadRequired => Failure::ReloadRequired,
        DesktopGrokBuildError::VerificationFailed => Failure::VerificationFailed,
        DesktopGrokBuildError::Settings(_) | DesktopGrokBuildError::Response(_) => {
            Failure::Rejected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::DesktopSettings;

    struct TestHost {
        commands: mpsc::Sender<Input>,
        admit: bool,
        disconnected: bool,
    }

    impl Write for TestHost {
        fn write(&mut self, mut frame: &[u8]) -> io::Result<usize> {
            let length = frame.len();
            match read_message::<Output>(&mut frame)? {
                Some(Output::Prepared) => {
                    self.commands.try_send(Input::Commit).unwrap();
                    if !self.admit {
                        self.commands.try_send(Input::Close).unwrap();
                    }
                }
                Some(Output::Finished(Event::Disconnected)) => self.disconnected = true,
                output => panic!("unexpected settings output: {output:?}"),
            }
            Ok(length)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn close_withdraws_a_queued_disconnect_before_publication() {
        for admit in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let store = DesktopSettingsStore::new(directory.path());
            let selected = GrokBuildAnswerSettings {
                model: "grok-4.7".into(),
            };
            let mut settings = DesktopSettings::default();
            settings
                .select_grok_build_answer(Some(selected.clone()))
                .unwrap();
            store.open_writer().unwrap().save(&settings).unwrap();

            let (commands, receiver) = mpsc::channel(4);
            commands
                .try_send(Input::Request(Command::Disconnect {
                    expected: selected.clone(),
                }))
                .unwrap();
            let mut host = TestHost {
                commands,
                admit,
                disconnected: false,
            };
            serve(directory.path().to_path_buf(), receiver, &mut host)
                .await
                .unwrap();
            assert_eq!(host.disconnected, admit);
            assert_eq!(
                store.read_existing().unwrap().grok_build_answer,
                (!admit).then_some(selected)
            );
        }
    }
}
