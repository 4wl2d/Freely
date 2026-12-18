use freely_desktop::chatgpt_plan::{
    ChatGptPlanVaultFactory, DesktopChatGptAccount, DesktopChatGptPlan, DesktopChatGptPlanError,
    DesktopChatGptSignInAttempt, DesktopChatGptSignInChoice, PresentedRegistration,
};
use freely_llm::{
    macos_keychain::KeychainInteraction, macos_plan_admission::settings_can_use_plan,
    ChatGptPlanSignOut, ChatGptPlanVault, MacChatGptPlanVault,
};
use freely_mac_host::local::{application_directory, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    read_message, write_message, ChatGptSettingsCommand as Command, ChatGptSettingsEvent as Event,
    ChatGptSettingsFailure as WireFailure, ChatGptSettingsModel, ChatGptSettingsSelection,
};
use freely_storage::DesktopSettingsStore;
use std::future::Future;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

const COMMAND_BUFFER: usize = 8;

/// Classify errors while their source types are still available. The
/// protocol owns backward-compatible spellings and the panel owns UI text.
struct Failure(WireFailure);

impl From<DesktopChatGptPlanError> for Failure {
    fn from(error: DesktopChatGptPlanError) -> Self {
        use freely_llm::{
            ChatGptAuthError as Auth, ChatGptPlanError as Plan, ChatGptPlanStateError as State,
        };
        use DesktopChatGptPlanError as Error;

        let error = error.into_plan_cause();
        Self(match &error {
            Error::Authentication(auth) => match auth {
                Auth::SessionExpired => WireFailure::SessionExpired,
                Auth::InvalidGrant => WireFailure::InvalidGrant,
                Auth::PlanPermissionMissing => WireFailure::PermissionMissing,
                Auth::PlanApprovalRequired => WireFailure::ApprovalRequired,
                Auth::Connection => WireFailure::Connection,
                Auth::CallbackUnavailable => WireFailure::CallbackUnavailable,
                Auth::Denied => WireFailure::Denied,
                Auth::ClientRejected => WireFailure::ClientRejected,
                Auth::TimedOut => WireFailure::TimedOut,
                Auth::InvalidIdentity => WireFailure::InvalidIdentity,
                _ => WireFailure::Other(error.to_string()),
            },
            Error::SignInRequired => WireFailure::SignInRequired,
            Error::Stored(State::ReauthorizationRequired) => WireFailure::ReauthorizationRequired,
            Error::Stored(State::SignOutPending) => WireFailure::SignOutPending,
            Error::Vault(_) | Error::Stored(State::Vault) => WireFailure::Vault,
            Error::SelectionChanged => WireFailure::SelectionChanged,
            Error::Provider(Plan::RateLimited { .. }) => WireFailure::RateLimited,
            Error::Provider(Plan::Unauthorized { .. }) => WireFailure::AccessDenied,
            Error::Provider(Plan::ModelUnavailable) => WireFailure::ModelUnavailable,
            Error::Provider(Plan::Network | Plan::Unavailable { .. }) => WireFailure::Connection,
            Error::Provider(Plan::TimedOut) => WireFailure::TimedOut,
            Error::Provider(Plan::Rejected { .. }) => WireFailure::RequestRejected,
            Error::Provider(Plan::MalformedStream) => WireFailure::MalformedStream,
            Error::Provider(Plan::ProviderFailure) => WireFailure::GenerationFailed,
            Error::Settings(_) => WireFailure::Settings,
            Error::Provider(Plan::Interrupted) | Error::VerificationFailed => {
                WireFailure::VerificationFailed
            }
            _ => WireFailure::Other(error.to_string()),
        })
    }
}

enum Input {
    Command(Command),
    Invalid,
}

enum Reply {
    Inspect,
    Event(Event),
    SignIn(Box<DesktopChatGptSignInAttempt>),
    Close,
}

enum Outcome<T> {
    Complete(T),
    CancelPending,
    Close,
}

pub(super) fn run() -> anyhow::Result<()> {
    let mut output = io::stdout().lock();
    let interaction = Arc::new(KeychainInteraction::default());
    let (store, owner) = match open_owner(interaction.clone()) {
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
    finish_channel(runtime.block_on(serve(owner, &store, &interaction, commands, &mut output)))
}

fn open_owner(
    interaction: Arc<KeychainInteraction>,
) -> Result<(DesktopSettingsStore, DesktopChatGptPlan), Failure> {
    if !DESKTOP_RELEASE {
        return Err(Failure(WireFailure::DesktopRequired));
    }
    let directory = application_directory().map_err(DesktopChatGptPlanError::from)?;
    // Background operations never open a Keychain dialog.
    if !interaction.set_suppressed(true).unwrap_or(false) {
        return Err(Failure(WireFailure::VaultInteraction));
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
    let mut input = io::stdin().lock();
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
    interaction: &KeychainInteraction,
    mut commands: mpsc::Receiver<Input>,
    output: &mut impl Write,
) -> io::Result<()> {
    let mut presented = None;
    while let Some(input) = commands.recv().await {
        let command = match input {
            Input::Command(Command::Close) => return Ok(()),
            Input::Command(command) => command,
            Input::Invalid => return report_invalid(output),
        };
        // Inspection only returns registration metadata and availability.
        // A standalone invocation cannot even cancel or revoke a user's grant.
        if !matches!(command, Command::Inspect) && !settings_can_use_plan() {
            report_failure(output, Failure(WireFailure::SignedBuildRequired))?;
            continue;
        }
        // Only an explicit, foreground retry can ask macOS for access. Restore
        // suppression before renewal, writes, or accepting another command.
        if let Command::RequestKeychainAccess { account_id } = &command {
            if !interaction.set_suppressed(false).unwrap_or(false) {
                return report_failure(output, Failure(WireFailure::VaultInteraction));
            }
            let result =
                parse_account(account_id).and_then(|id| owner.resume(id).map_err(Failure::from));
            if !interaction.set_suppressed(true).unwrap_or(false) {
                return report_failure(output, Failure(WireFailure::VaultInteraction));
            }
            if let Err(error) = result {
                report_failure(output, error)?;
                continue;
            }
        }
        let signing_in = matches!(
            &command,
            Command::BeginNewAccount | Command::ResumePending | Command::Reauthorize { .. }
        );
        // Consume an inspection at most once. A delayed cancellation of a
        // completed sign-in cannot remove a newly issued registration.
        let expected = if signing_in || matches!(command, Command::CancelPending) {
            presented.take()
        } else {
            None
        };
        let attempt = match wait_for(
            execute(&mut owner, store, command, expected),
            &mut commands,
            store,
            &mut presented,
            output,
            signing_in,
        )
        .await?
        {
            Outcome::Complete(Ok(Reply::Inspect)) => {
                report_result(output, inspect(store, &mut presented))?;
                continue;
            }
            Outcome::Complete(Ok(Reply::Event(event))) => {
                publish(output, event)?;
                continue;
            }
            Outcome::Complete(Ok(Reply::SignIn(attempt))) => *attempt,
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
        match wait_for(
            owner.complete(attempt),
            &mut commands,
            store,
            &mut presented,
            output,
            true,
        )
        .await?
        {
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
    presented: &mut Option<PresentedRegistration>,
    output: &mut impl Write,
    can_cancel_pending: bool,
) -> io::Result<Outcome<T>> {
    tokio::pin!(operation);
    let mut started = false;
    let close = loop {
        let input = tokio::select! {
            biased;
            input = commands.recv() => input,
            result = async {
                started = true;
                operation.as_mut().await
            } => return Ok(Outcome::Complete(result)),
        };
        let reply = match input {
            None | Some(Input::Command(Command::Close)) => break Ok(()),
            Some(Input::Invalid) => break report_invalid(output),
            Some(Input::Command(Command::CancelPending)) if can_cancel_pending => {
                return Ok(Outcome::CancelPending);
            }
            Some(Input::Command(Command::Inspect)) => {
                report_result(output, inspect(store, presented))
            }
            Some(Input::Command(_)) => publish(
                output,
                Event::Failed {
                    message: WireFailure::Busy,
                },
            ),
        };
        if reply.is_err() {
            break reply;
        }
    };
    // A credential rotation may have durably moved the grant to Refreshing.
    // Drain it on both Close and channel loss, without starting a new operation
    // or keeping a browser authorization alive after its UI disappears.
    if started && !can_cancel_pending {
        let _ = operation.await;
    }
    close.map(|()| Outcome::Close)
}

async fn execute(
    owner: &mut DesktopChatGptPlan,
    store: &DesktopSettingsStore,
    command: Command,
    expected: Option<PresentedRegistration>,
) -> Result<Reply, Failure> {
    let event = match command {
        Command::Inspect => return Ok(Reply::Inspect),
        Command::BeginNewAccount => {
            let attempt = owner.begin(DesktopChatGptSignInChoice::NewAccount).await?;
            return Ok(Reply::SignIn(Box::new(attempt)));
        }
        Command::ResumePending => {
            let shown = expected.ok_or(Failure(WireFailure::SelectionChanged))?;
            return Ok(Reply::SignIn(Box::new(shown.resume(owner).await?)));
        }
        Command::Reauthorize { account_id } => {
            let choice = DesktopChatGptSignInChoice::ExistingAccount(parse_account(&account_id)?);
            return Ok(Reply::SignIn(Box::new(owner.begin(choice).await?)));
        }
        Command::RequestKeychainAccess { account_id } | Command::Profile { account_id } => {
            let account = parse_account(&account_id)?;
            owner.check_account_grant(account).await?;
            profile(owner, account)?
        }
        Command::ApprovePlanUse { account_id } => {
            let account = parse_account(&account_id)?;
            owner.check_account_grant(account).await?;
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
        Command::CancelPending => {
            let shown = expected.ok_or(Failure(WireFailure::SelectionChanged))?;
            // The store compares the exact displayed registration under the
            // writer lock. Reloading it here would target a replacement.
            shown.discard(owner).map_err(|error| {
                if matches!(error, DesktopChatGptPlanError::PendingMissing) {
                    Failure(WireFailure::SelectionChanged)
                } else {
                    Failure::from(error)
                }
            })?;
            Event::Cancelled
        }
        Command::Close => return Ok(Reply::Close),
    };
    Ok(Reply::Event(event))
}

fn parse_account(account_id: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(account_id).map_err(|_| Failure(WireFailure::InvalidAccount))
}

fn inspect(
    store: &DesktopSettingsStore,
    presented: &mut Option<PresentedRegistration>,
) -> Result<Event, Failure> {
    *presented = None;
    let settings = store
        .read_existing()
        .map_err(DesktopChatGptPlanError::from)?;
    // Keep the matching installation and issued client inside this helper.
    // A restarted helper has no inspection to resume or discard.
    *presented = PresentedRegistration::displayed(&settings);
    let account_ids = settings.chatgpt.map_or_else(Vec::new, |plan| {
        plan.accounts()
            .iter()
            .map(|account| account.account_id.to_string())
            .collect()
    });
    Ok(Event::State {
        account_ids,
        registration_pending: presented.is_some(),
        signed_build_required: !settings_can_use_plan(),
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

fn report_result(output: &mut impl Write, result: Result<Event, Failure>) -> io::Result<()> {
    match result {
        Ok(event) => publish(output, event),
        Err(error) => report_failure(output, error),
    }
}

fn report_failure(output: &mut impl Write, error: Failure) -> io::Result<()> {
    publish(output, Event::Failed { message: error.0 })
}

fn report_invalid(output: &mut impl Write) -> io::Result<()> {
    publish(
        output,
        Event::Failed {
            message: WireFailure::InvalidCommand,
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
                    message: WireFailure::CatalogTooLarge,
                },
            )
        }
        result => result,
    }
}

#[cfg(test)]
mod tests;
