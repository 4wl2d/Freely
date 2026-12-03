use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError, VerifiedGrokBuildModel};
use freely_llm::{mac_grok_receipts_clear, GrokBuildError, LlmError};
use freely_mac_host::local::{
    application_directory, require_grok_role, HelperRole, DESKTOP_RELEASE,
};
use freely_mac_host::protocol::{
    read_message, write_message, GrokBuildSettingsCommand as Command,
    GrokBuildSettingsEvent as Event, GrokBuildSettingsFailure as Failure,
    GrokBuildSettingsInput as Input, GrokBuildSettingsOutput as Output,
    GROK_BUILD_SETTINGS_LOCK_FD_ENV,
};
use freely_storage::{DesktopSettingsStore, GrokBuildAnswerSettings};
use std::fs::File;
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
    let role = protect_host_lock()?
        .and_then(|fd| require_grok_role(HelperRole::GrokBuildSettings, fd).ok());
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
            runtime.block_on(serve(directory, role, commands, &mut output))
        }
        _ => finish(&mut output, Err(Failure::Unavailable)),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => anyhow::bail!("Grok Build settings channel failed"),
    }
}

fn protect_host_lock() -> anyhow::Result<Option<std::os::fd::RawFd>> {
    let Some(fd) = std::env::var_os(GROK_BUILD_SETTINGS_LOCK_FD_ENV) else {
        return Ok(None);
    };
    let fd = fd
        .to_str()
        .and_then(|fd| fd.parse::<std::os::fd::RawFd>().ok())
        .filter(|fd| *fd >= 3)
        .ok_or_else(|| anyhow::anyhow!("Grok Build settings lock is invalid"))?;
    // Keep the host lock with FreelySession and out of the CLI/browser processes.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    anyhow::ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == 0,
        "Grok Build settings lock is unavailable"
    );
    Ok(Some(fd))
}

async fn serve(
    directory: PathBuf,
    role: Option<File>,
    mut commands: mpsc::Receiver<Input>,
    output: &mut impl Write,
) -> io::Result<()> {
    let Some(Input::Request(command)) = commands.recv().await else {
        return Ok(());
    };
    if role.is_none() && !matches!(command, Command::Disconnect { .. }) {
        return finish(output, Err(Failure::Unavailable));
    }
    let result = tokio::select! {
        biased;
        _ = commands.recv() => return Ok(()),
        result = execute(&directory, command, role) => result,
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
        Err(error) => finish(output, Err(error)),
    }
}

fn native_owner(directory: &Path, role: Option<File>) -> Result<DesktopGrokBuild, Failure> {
    let role = role.ok_or(Failure::Unavailable)?;
    if !matches!(mac_grok_receipts_clear(directory), Ok(true)) {
        return Err(Failure::Unavailable);
    }
    let helper = std::env::current_exe().map_err(|_| Failure::Unavailable)?;
    let directory = directory.to_path_buf();
    let owner = DesktopGrokBuild::installed(directory.clone()).map_err(failure)?;
    Ok(owner.with_mac_launch_gate(helper, directory, role))
}

async fn execute(directory: &Path, command: Command, role: Option<File>) -> Result<Reply, Failure> {
    match command {
        Command::SignIn | Command::Catalog => {
            let owner = native_owner(directory, role)?;
            let models = if matches!(command, Command::SignIn) {
                owner.sign_in().await.map_err(failure)?
            } else {
                owner.models().await.map_err(failure)?
            };
            Ok(Reply::Finished(Event::Catalog { models }))
        }
        Command::Verify { model } => {
            let owner = native_owner(directory, role)?;
            let proof = owner.verify_model(&model).await.map_err(failure)?;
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
    async fn native_settings_need_the_role_and_a_clear_receipt_directory() {
        let directory = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        for owns_role in [false, true] {
            if owns_role {
                std::os::unix::fs::symlink(
                    "unrelated-path",
                    directory.path().join("GrokGroupReceipts"),
                )
                .unwrap();
            }
            for command in [
                Command::SignIn,
                Command::Catalog,
                Command::Verify {
                    model: "grok-4.7".into(),
                },
            ] {
                let (commands, receiver) = mpsc::channel(4);
                commands.try_send(Input::Request(command)).unwrap();
                let mut output = Vec::new();
                serve(
                    directory.path().to_path_buf(),
                    owns_role.then(|| File::open(directory.path()).unwrap()),
                    receiver,
                    &mut output,
                )
                .await
                .unwrap();
                assert!(matches!(
                    read_message::<Output>(&mut output.as_slice()).unwrap(),
                    Some(Output::Finished(Event::Failed(Failure::Unavailable)))
                ));
            }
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
            serve(directory.path().to_path_buf(), None, receiver, &mut host)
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
