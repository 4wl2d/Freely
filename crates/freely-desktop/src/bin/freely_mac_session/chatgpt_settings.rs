use freely_desktop::chatgpt_plan::{
    ChatGptPlanVaultFactory, DesktopChatGptAccount, DesktopChatGptPlan, DesktopChatGptPlanError,
    DesktopChatGptSignInAttempt, DesktopChatGptSignInChoice,
};
use freely_llm::{
    macos_keychain::KeychainInteraction, ChatGptPlanSignOut, ChatGptPlanVault, MacChatGptPlanVault,
};
use freely_mac_host::local::{application_directory, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    read_message, write_message, ChatGptSettingsCommand as Command, ChatGptSettingsEvent as Event,
    ChatGptSettingsModel, ChatGptSettingsSelection,
};
use freely_storage::DesktopSettingsStore;
use std::future::Future;
use std::io::{self, BufReader, Write};
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

const COMMAND_BUFFER: usize = 8;

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("ChatGPT settings require Freely Desktop.")]
    DesktopRequired,
    #[error("Unable to configure protected ChatGPT credential storage.")]
    VaultInteraction,
    #[error("Choose a valid ChatGPT account.")]
    AccountId,
    #[error(transparent)]
    Plan(#[from] DesktopChatGptPlanError),
}

enum Input {
    Command(Command),
    Invalid,
}

enum Reply {
    Event(Event),
    SignIn(DesktopChatGptSignInAttempt),
    Close,
}

enum Outcome<T> {
    Complete(T),
    CancelPending,
    Close,
}

pub(super) fn run() -> anyhow::Result<()> {
    let mut output = io::stdout().lock();
    let (store, owner) = match open_owner() {
        Ok(settings) => settings,
        Err(error) => return finish_channel(report_failure(&mut output, error)),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (sender, commands) = mpsc::channel(COMMAND_BUFFER);
    std::thread::Builder::new()
        .name("freely-chatgpt-settings-input".into())
        .spawn(move || read_commands(sender))?;
    finish_channel(runtime.block_on(serve(owner, &store, commands, &mut output)))
}

fn open_owner() -> Result<(DesktopSettingsStore, DesktopChatGptPlan), Failure> {
    if !DESKTOP_RELEASE {
        return Err(Failure::DesktopRequired);
    }
    let directory = application_directory().map_err(DesktopChatGptPlanError::from)?;
    let interaction = Arc::new(KeychainInteraction::default());
    // The helper has no AppKit loop. A locked or unavailable vault should
    // fail the settings operation without opening a native dialog.
    if !interaction.set_suppressed(true).unwrap_or(false) {
        return Err(Failure::VaultInteraction);
    }
    let vault_root = directory.clone();
    let factory: ChatGptPlanVaultFactory = Arc::new(move |account_id| {
        Ok(Box::new(MacChatGptPlanVault::open(
            &vault_root,
            account_id,
            interaction.clone(),
        )?) as Box<dyn ChatGptPlanVault>)
    });
    let owner = DesktopChatGptPlan::new(DesktopSettingsStore::new(&directory), factory)?;
    Ok((DesktopSettingsStore::new(directory), owner))
}

fn finish_channel(result: io::Result<()>) -> anyhow::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => anyhow::bail!("ChatGPT settings channel failed"),
    }
}

fn read_commands(sender: mpsc::Sender<Input>) {
    let mut input = BufReader::new(io::stdin().lock());
    loop {
        match read_message(&mut input) {
            Ok(Some(command)) => {
                if sender.blocking_send(Input::Command(command)).is_err() {
                    return;
                }
            }
            Ok(None) => return,
            Err(_) => {
                // Never forward parser diagnostics or input bytes.
                let _ = sender.blocking_send(Input::Invalid);
                return;
            }
        }
    }
}

async fn serve(
    mut owner: DesktopChatGptPlan,
    store: &DesktopSettingsStore,
    mut commands: mpsc::Receiver<Input>,
    output: &mut impl Write,
) -> io::Result<()> {
    while let Some(input) = commands.recv().await {
        let command = match input {
            Input::Command(Command::Close) => return Ok(()),
            Input::Command(command) => command,
            Input::Invalid => return report_invalid(output),
        };
        let signing_in = matches!(
            &command,
            Command::BeginNewAccount | Command::ResumePending | Command::Reauthorize { .. }
        );
        let attempt = match wait_for(
            execute(&mut owner, store, command),
            &mut commands,
            store,
            output,
            signing_in,
        )
        .await?
        {
            Outcome::Complete(Ok(Reply::Event(event))) => {
                publish(output, event)?;
                continue;
            }
            Outcome::Complete(Ok(Reply::SignIn(attempt))) => attempt,
            Outcome::Complete(Ok(Reply::Close)) => return Ok(()),
            Outcome::Complete(Err(error)) => {
                report_failure(output, error)?;
                continue;
            }
            Outcome::CancelPending => {
                publish(output, Event::Cancelled)?;
                continue;
            }
            Outcome::Close => return Ok(()),
        };

        publish(
            output,
            Event::BrowserAuthorization {
                url: attempt.authorization_url().as_str().to_owned(),
            },
        )?;
        match wait_for(owner.complete(attempt), &mut commands, store, output, true).await? {
            Outcome::Complete(Ok(registration)) => {
                report_result(output, profile(&mut owner, registration.account_id))?;
            }
            Outcome::Complete(Err(error)) => report_failure(output, error.into())?,
            // Keep a durable registration available for Resume. An idle
            // CancelPending explicitly removes the saved registration instead.
            Outcome::CancelPending => publish(output, Event::Cancelled)?,
            Outcome::Close => return Ok(()),
        }
    }
    Ok(())
}

async fn wait_for<T>(
    operation: impl Future<Output = T>,
    commands: &mut mpsc::Receiver<Input>,
    store: &DesktopSettingsStore,
    output: &mut impl Write,
    can_cancel_pending: bool,
) -> io::Result<Outcome<T>> {
    tokio::pin!(operation);
    let started = std::cell::Cell::new(false);
    let monitored = std::future::poll_fn(|cx| {
        started.set(true);
        operation.as_mut().poll(cx)
    });
    tokio::pin!(monitored);
    loop {
        tokio::select! {
            biased;
            input = commands.recv() => match input {
                Some(Input::Command(Command::Close)) => {
                    // An in-flight credential rotation may have durably moved
                    // the grant to Refreshing. Complete it quietly on UI close.
                    if started.get() && !can_cancel_pending {
                        let _ = (&mut monitored).await;
                    }
                    return Ok(Outcome::Close);
                }
                None => return Ok(Outcome::Close),
                Some(Input::Command(Command::CancelPending)) if can_cancel_pending => {
                    return Ok(Outcome::CancelPending);
                }
                Some(Input::Command(Command::Inspect)) => report_result(output, inspect(store))?,
                Some(Input::Command(_)) => publish(output, Event::Failed {
                    message: "A ChatGPT settings operation is already in progress.".into(),
                })?,
                Some(Input::Invalid) => {
                    report_invalid(output)?;
                    return Ok(Outcome::Close);
                }
            },
            result = &mut monitored => return Ok(Outcome::Complete(result)),
        }
    }
}

async fn execute(
    owner: &mut DesktopChatGptPlan,
    store: &DesktopSettingsStore,
    command: Command,
) -> Result<Reply, Failure> {
    let event = match command {
        Command::Inspect => inspect(store)?,
        Command::BeginNewAccount => {
            let attempt = owner.begin(DesktopChatGptSignInChoice::NewAccount).await?;
            return Ok(Reply::SignIn(attempt));
        }
        Command::ResumePending => {
            let attempt = owner
                .begin(DesktopChatGptSignInChoice::ResumePending)
                .await?;
            return Ok(Reply::SignIn(attempt));
        }
        Command::Reauthorize { account_id } => {
            let choice = DesktopChatGptSignInChoice::ExistingAccount(parse_account(&account_id)?);
            return Ok(Reply::SignIn(owner.begin(choice).await?));
        }
        Command::Profile { account_id } => profile(owner, parse_account(&account_id)?)?,
        Command::ApprovePlanUse { account_id } => {
            let account = parse_account(&account_id)?;
            owner.approve_plan_use(account)?;
            profile(owner, account)?
        }
        Command::Catalog { account_id } => {
            let account = parse_account(&account_id)?;
            let models = owner
                .catalog(account)
                .await?
                .into_iter()
                .map(|model| ChatGptSettingsModel {
                    slug: model.slug,
                    display_name: model.display_name,
                })
                .collect();
            Event::Catalog {
                account_id: account.to_string(),
                models,
            }
        }
        Command::VerifyAndSelect {
            account_id,
            model_slug,
        } => {
            let account = parse_account(&account_id)?;
            let committed = owner
                .verify_and_select_model_with_retirement(account, &model_slug)
                .await?;
            // Close drains this operation without delivering its event. Finish
            // cleanup here while this helper still suppresses Keychain dialogs.
            let cleanup_failed = freely_desktop::custom_answer::retire_displaced_credentials(
                store,
                committed.retired_api,
                committed.retired_custom,
            )
            .is_err();
            Event::Selected {
                saved: ChatGptSettingsSelection {
                    account_id: account.to_string(),
                    model_slug,
                },
                cleanup_failed,
                retired_custom_answer: None,
            }
        }
        Command::Disconnect { account_id } => {
            let account = parse_account(&account_id)?;
            let result = owner.disconnect(account).await?;
            Event::Disconnected {
                account_id: account.to_string(),
                remote_revoked: result == ChatGptPlanSignOut::Revoked,
            }
        }
        Command::CancelPending => cancel_pending(owner)?,
        Command::Close => return Ok(Reply::Close),
    };
    Ok(Reply::Event(event))
}

fn parse_account(account_id: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(account_id).map_err(|_| Failure::AccountId)
}

fn inspect(store: &DesktopSettingsStore) -> Result<Event, Failure> {
    let settings = store
        .read_existing()
        .map_err(DesktopChatGptPlanError::from)?;
    let (account_ids, registration_pending) = settings.chatgpt.map_or_else(
        || (Vec::new(), false),
        |plan| {
            let accounts = plan
                .accounts()
                .iter()
                .map(|account| account.account_id.to_string())
                .collect();
            (accounts, plan.pending_registration().is_some())
        },
    );
    Ok(Event::State {
        account_ids,
        registration_pending,
        selected: settings
            .chatgpt_answer
            .map(|answer| ChatGptSettingsSelection {
                account_id: answer.account_id.to_string(),
                model_slug: answer.model_slug,
            }),
    })
}

fn profile(owner: &mut DesktopChatGptPlan, account_id: Uuid) -> Result<Event, Failure> {
    let DesktopChatGptAccount {
        account_id,
        display_name,
        email,
        plan_permission_granted,
        plan_use_approved,
    } = owner.account_profile(account_id)?;
    Ok(Event::Account {
        account_id: account_id.to_string(),
        display_name,
        email,
        plan_permission_granted,
        plan_use_approved,
    })
}

fn cancel_pending(owner: &mut DesktopChatGptPlan) -> Result<Event, Failure> {
    if let Some(registrations) = owner.registrations()? {
        if let Some(pending) = registrations.pending_registration() {
            owner.cancel_pending(registrations.host_id(), pending)?;
        }
    }
    Ok(Event::Cancelled)
}

fn report_result(output: &mut impl Write, result: Result<Event, Failure>) -> io::Result<()> {
    match result {
        Ok(event) => publish(output, event),
        Err(error) => report_failure(output, error),
    }
}

fn report_failure(output: &mut impl Write, error: Failure) -> io::Result<()> {
    publish(
        output,
        Event::Failed {
            message: error.to_string(),
        },
    )
}

fn report_invalid(output: &mut impl Write) -> io::Result<()> {
    publish(
        output,
        Event::Failed {
            message: "Invalid ChatGPT settings command.".into(),
        },
    )
}

fn publish(output: &mut impl Write, event: Event) -> io::Result<()> {
    match write_message(output, &event) {
        Err(error)
            if error.kind() == io::ErrorKind::InvalidData
                && matches!(event, Event::Catalog { .. }) =>
        {
            write_message(
                output,
                &Event::Failed {
                    message: "The ChatGPT model catalog is too large.".into(),
                },
            )
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn close_and_cancel_drop_a_started_browser_operation() {
        struct MarkDrop(Arc<AtomicBool>);

        impl Drop for MarkDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        for (command, should_cancel) in [(Command::CancelPending, true), (Command::Close, false)] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let mark = MarkDrop(cancelled.clone());
            let (sender, mut commands) = mpsc::channel(1);
            let (start, started) = oneshot::channel();
            let mut output = Vec::new();
            let operation = async move {
                let _mark = mark;
                start.send(()).unwrap();
                pending::<()>().await
            };
            let control = async move {
                started.await.unwrap();
                assert!(sender.send(Input::Command(command)).await.is_ok());
            };
            let (_, result) = tokio::join!(
                control,
                wait_for(operation, &mut commands, &store, &mut output, true)
            );
            assert!(matches!(
                (result.unwrap(), should_cancel),
                (Outcome::CancelPending, true) | (Outcome::Close, false)
            ));
            assert!(cancelled.load(Ordering::Relaxed));
            assert!(output.is_empty());
        }
    }

    #[test]
    fn oversized_catalog_returns_a_bounded_failure() {
        let mut output = Vec::new();
        publish(
            &mut output,
            Event::Catalog {
                account_id: Uuid::new_v4().to_string(),
                models: vec![ChatGptSettingsModel {
                    slug: "oversized".into(),
                    display_name: "x".repeat(1024 * 1024),
                }],
            },
        )
        .unwrap();
        let mut frame = io::Cursor::new(output);
        assert!(matches!(
            read_message::<Event>(&mut frame).unwrap(),
            Some(Event::Failed { message }) if message == "The ChatGPT model catalog is too large."
        ));
        assert!(read_message::<Event>(&mut frame).unwrap().is_none());
    }

    #[tokio::test]
    async fn close_lets_a_started_non_browser_transaction_finish_without_a_reply() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let (sender, mut commands) = mpsc::channel(1);
        let (start, started) = oneshot::channel();
        let (finish, finished) = oneshot::channel();
        let mut output = Vec::new();
        let operation = async move {
            start.send(()).unwrap();
            finished.await.unwrap();
        };
        let control = async move {
            started.await.unwrap();
            assert!(sender.send(Input::Command(Command::Close)).await.is_ok());
            tokio::task::yield_now().await;
            assert!(finish.send(()).is_ok());
        };
        let (_, result) = tokio::join!(
            control,
            wait_for(operation, &mut commands, &store, &mut output, false)
        );
        assert!(matches!(result.unwrap(), Outcome::Close));
        assert!(output.is_empty());
    }
}
