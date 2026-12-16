//! The separate, headless Plan helper only accepts its signed host's inherited
//! channels. Its role never initializes AppKit or performs interactive login.

use super::super::{
    ChatGptPlanVaultFactory, DesktopChatGptPlan, DesktopChatGptPlanError, DesktopChatGptSession,
};
use super::{owner, write_ready, PlanAdmission, WRITE_TIMEOUT};
use crate::pending_settings::PendingSettingsWork;
use anyhow::{ensure, Context, Result};
use freely_llm::macos_keychain::KeychainInteraction;
use freely_llm::macos_plan_admission::PlanParent;
use freely_llm::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, MacChatGptPlanVault, SharedRequestBudget,
    UploadAdmission,
};
use freely_mac_host::local::{
    application_directory, plan_owner_lock_path, runtime_directory, DESKTOP_RELEASE,
};
use freely_mac_host::plan_owner::{BindingFailure, Command, Receipt, Scope};
use freely_mac_host::protocol::{read_message, write_message};
#[cfg(test)]
use freely_storage::ChatGptPlanAnswerSettings;
use freely_storage::{DesktopSettings, DesktopSettingsStore};
use std::ffi::OsStr;
use std::fs::File;
use std::future::{poll_fn, Future};
use std::io::{self, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::Poll;
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
#[cfg(test)]
use uuid::Uuid;

fn read_scope(scope: &Scope, store: &DesktopSettingsStore) -> Result<DesktopSettings> {
    let (settings, revision) = store.read_with_revision()?;
    check_scope(scope, &settings, revision)?;
    Ok(settings)
}

fn check_scope(
    scope: &Scope,
    settings: &DesktopSettings,
    revision: Option<[u8; 32]>,
) -> Result<()> {
    ensure!(
        scope.matches_settings(settings, revision),
        "The saved ChatGPT plan changed before the meeting"
    );
    Ok(())
}

pub fn run_inherited(descriptors: &OsStr) -> Result<()> {
    ensure!(DESKTOP_RELEASE, "Plan owner requires Freely Desktop");
    let [lock, data, end, control] = take_launch_fds(descriptors)?;
    let (parent, data, end, control) = PlanParent::authenticate_owner_channels(data, end, control)?;
    let _lock = verify_role_lock(lock)?;
    let mut output = control.try_clone()?;
    output.set_write_timeout(Some(WRITE_TIMEOUT))?;
    control.set_read_timeout(Some(WRITE_TIMEOUT))?;
    let mut input = BufReader::new(control);
    let scope = match read_message(&mut input)? {
        Some(Command::Initialize { scope }) => scope,
        None => return Ok(()),
        Some(_) => anyhow::bail!("Plan owner did not receive its private initialization"),
    };
    input.get_ref().set_read_timeout(None)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (authorizer, begin) = oneshot::channel();
    let (replies, mut observed) = mpsc::channel(5);
    std::thread::Builder::new()
        .name("freely-plan-owner-input".into())
        .spawn(move || {
            if let Ok(Some(command)) = read_message(&mut input) {
                let _ = authorizer.send(command);
            }
        })?;
    let writer = std::thread::Builder::new()
        .name("freely-plan-owner-receipts".into())
        .spawn(move || -> io::Result<()> {
            while let Some(receipt) = observed.blocking_recv() {
                write_message(&mut output, &receipt)?;
            }
            Ok(())
        })?;
    let result = runtime.block_on(run(parent, data, end, scope, begin, replies));
    let delivered = writer
        .join()
        .map_err(|_| anyhow::anyhow!("Plan owner receipt writer stopped"))?;
    result.and(delivered.map_err(Into::into))
}

fn take_launch_fds(value: &OsStr) -> Result<[OwnedFd; 4]> {
    let invalid = || anyhow::anyhow!("Plan owner requires its private launch descriptors");
    let fields = value.to_str().ok_or_else(invalid)?;
    let numbers: Vec<RawFd> = fields
        .splitn(5, ',')
        .map(str::parse)
        .collect::<Result<_, _>>()?;
    let numbers: [RawFd; 4] = numbers.try_into().map_err(|_| invalid())?;
    for (index, &fd) in numbers.iter().enumerate() {
        ensure!(
            fd >= 3 && !numbers[..index].contains(&fd),
            "Invalid Plan owner descriptor"
        );
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        ensure!(
            flags != -1 && flags & libc::FD_CLOEXEC == 0,
            "Plan owner descriptor was not inherited"
        );
    }
    // Exec transferred each distinct, live descriptor. No worker is running
    // yet, and this function claims each descriptor exactly once.
    let owned = numbers.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    for fd in &owned {
        ensure!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != -1,
            "Plan owner descriptor could not be protected"
        );
    }
    Ok(owned)
}

fn verify_role_lock(lock: OwnedFd) -> Result<File> {
    let lock = File::from(lock);
    let inherited = lock.metadata()?;
    let installed = std::fs::symlink_metadata(plan_owner_lock_path(&runtime_directory()?))?;
    ensure!(
        installed.is_file()
            && installed.uid() == unsafe { libc::geteuid() }
            && installed.mode() & 0o077 == 0
            && installed.dev() == inherited.dev()
            && installed.ino() == inherited.ino()
            && unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "Plan owner role lock is unavailable"
    );
    Ok(lock)
}

/// Only the host holds the writer of this lifetime socket. Any received
/// bytes, EOF or an invalid descriptor permanently close admission.
struct EndLease {
    socket: UnixStream,
    closed: AtomicBool,
}

impl EndLease {
    fn new(socket: StdUnixStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket: UnixStream::from_std(socket)?,
            closed: AtomicBool::new(false),
        })
    }

    fn is_open(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let mut byte = 0_u8;
        // Never consume data. The same kernel state then fences upload on a
        // different runtime worker before the asynchronous observer wakes.
        let count = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                std::ptr::from_mut(&mut byte).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if count == -1 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
            return !self.closed.load(Ordering::Acquire);
        }
        self.closed.store(true, Ordering::Release);
        false
    }

    async fn wait_for_end(&self) {
        while self.is_open() {
            if self.socket.readable().await.is_err() {
                break;
            }
            match self.socket.try_io(Interest::READABLE, || {
                if self.is_open() {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    Ok(())
                }
            }) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                _ => break,
            }
        }
        self.closed.store(true, Ordering::Release);
    }
}

struct LeasedPlan {
    session: DesktopChatGptSession,
    end: Arc<EndLease>,
}

impl LlmProviding for LeasedPlan {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        owner::RelayPlanProvider::stream_admitted(self, request, Arc::new(|| true))
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.session.cancel_all()
    }
}

impl owner::RelayPlanProvider for LeasedPlan {
    fn stream_admitted(
        &self,
        request: LlmRequest,
        upload: UploadAdmission,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        let end = Arc::clone(&self.end);
        Box::pin(async move {
            if !end.is_open() {
                return Err(LlmError::Cancelled);
            }
            let upload = Arc::new(move || upload() && end.is_open());
            self.session
                .stream_with_upload_admission(request, Some(upload))
                .await
        })
    }
}

async fn run(
    parent: PlanParent,
    data: StdUnixStream,
    end: StdUnixStream,
    scope: Scope,
    begin: oneshot::Receiver<Command>,
    replies: mpsc::Sender<Receipt>,
) -> Result<()> {
    let end = Arc::new(EndLease::new(end)?);
    data.set_nonblocking(true)?;
    let mut data = UnixStream::from_std(data)?;
    let directory = application_directory()?;
    let store = DesktopSettingsStore::new(&directory);
    read_scope(&scope, &store)?;
    let pending = PendingSettingsWork::default();
    let result = async {
        if !end.is_open() {
            return Ok(());
        }
        parent.check_current()?;
        let interaction = Arc::new(KeychainInteraction::default());
        ensure!(
            interaction.set_suppressed(true)?,
            "Plan Keychain interaction did not become noninteractive"
        );
        report(&replies, Receipt::HeadlessReady { lease: scope.lease })?;
        let plan = tokio::select! {
            biased;
            _ = end.wait_for_end() => return Ok(()),
            ready = bind_plan(&parent, &end, &directory, &store, &scope, interaction, &pending) => ready,
        };
        if !end.is_open() {
            return Ok(());
        }
        parent.check_current()?;
        read_scope(&scope, &store)?;
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                let error = error.downcast::<DesktopChatGptPlanError>()?;
                report(&replies, Receipt::BindingFailed {
                    lease: scope.lease,
                    revision: scope.revision,
                    reason: binding_failure(error),
                })?;
                return Ok(());
            }
        };
        tokio::select! {
            biased;
            // A partial Ready is never reused when End closes the stream.
            _ = end.wait_for_end() => return Ok(()),
            sent = timeout(WRITE_TIMEOUT, write_ready(&mut data)) => sent??,
        }
        report(
            &replies,
            Receipt::Prepared {
                lease: scope.lease,
                revision: scope.revision,
            },
        )?;

        let provider = LeasedPlan {
            session: plan,
            end: Arc::clone(&end),
        };
        let admission = Arc::new(PlanAdmission::default());
        let relay = owner::serve(data, &admission, &provider);
        tokio::pin!(relay);
        let begin_result = tokio::select! {
            biased;
            _ = end.wait_for_end() => Ok(false),
            received = begin => match received {
                Ok(Command::Begin { lease, revision }) => (|| {
                    ensure!(
                        lease == scope.lease && revision == scope.revision,
                        "Unexpected Plan Begin"
                    );
                    parent.check_current()?;
                    read_scope(&scope, &store)?;
                    if end.is_open() {
                        admission.authorize()
                    } else {
                        Ok(false)
                    }
                })(),
                Ok(Command::Initialize { .. }) => Err(anyhow::anyhow!("Unexpected Plan initialization")),
                Err(_) => Ok(false),
            },
            result = &mut relay => return result,
        };
        if !matches!(&begin_result, Ok(true)) {
            admission.close();
            let drained = relay.await;
            return begin_result.map(|_| ()).and(drained);
        }
        if let Err(error) = report(
            &replies,
            Receipt::Begun {
                lease: scope.lease,
                revision: scope.revision,
            },
        ) {
            admission.close();
            let _ = relay.await;
            return Err(error);
        }
        tokio::select! {
            biased;
            _ = end.wait_for_end() => {
                admission.close();
                relay.await
            }
            result = &mut relay => result,
        }
    }
    .await;

    // Inference drain is complete even if an already admitted credential
    // transaction is still running on the owner's runtime.
    let retirement = report_retirement(scope.lease, &replies, &pending).await;
    result.and(retirement)
}

fn binding_failure(error: DesktopChatGptPlanError) -> BindingFailure {
    use freely_llm::{ChatGptPlanError, ChatGptPlanStateError};
    use DesktopChatGptPlanError as Error;

    match error.into_plan_cause() {
        error if error.requires_reconnect() => BindingFailure::Reconnect,
        Error::Vault(_) | Error::Stored(ChatGptPlanStateError::Vault) => BindingFailure::Vault,
        Error::Provider(ChatGptPlanError::RateLimited { .. }) => BindingFailure::RateLimited,
        _ => BindingFailure::Unavailable,
    }
}

async fn report_retirement(
    lease: [u8; 16],
    replies: &mpsc::Sender<Receipt>,
    pending: &PendingSettingsWork,
) -> Result<()> {
    let stopped = report(replies, Receipt::InferenceDrained { lease });
    pending.settle().await;
    stopped?;
    report(replies, Receipt::AuthSettled { lease })
}

async fn bind_plan(
    parent: &PlanParent,
    end: &EndLease,
    directory: &Path,
    store: &DesktopSettingsStore,
    scope: &Scope,
    interaction: Arc<KeychainInteraction>,
    pending: &PendingSettingsWork,
) -> Result<DesktopChatGptSession> {
    let writer = store.open_writer()?;
    let expected = read_scope(scope, store)?;
    parent.check_current()?;
    let vault_directory = directory.to_owned();
    let factory: ChatGptPlanVaultFactory = Arc::new(move |account_id| {
        let vault =
            MacChatGptPlanVault::open(&vault_directory, account_id, Arc::clone(&interaction))?;
        Ok(Box::new(vault))
    });
    let plan = DesktopChatGptPlan::new(DesktopSettingsStore::new(directory), factory)?;
    let selection = scope.selected.clone();
    let budget = Arc::<SharedRequestBudget>::default();
    budget.configure(expected.preferences.ai.requests_per_minute);
    ensure!(
        end.is_open(),
        "The headless Plan lease closed before binding"
    );
    let mut bind =
        Box::pin(plan.bind_selected_session_with_pending_settings(&selection, budget, pending));
    // The first poll opens the exact vault while this revision is locked.
    // Keep that lock out of discovery, refresh and catalog network waits.
    let first = poll_fn(|cx| Poll::Ready(bind.as_mut().poll(cx))).await;
    drop(writer);
    match first {
        Poll::Ready(result) => Ok(result?),
        Poll::Pending => bind.await.context("The saved ChatGPT plan binding stopped"),
    }
}

fn report(replies: &mpsc::Sender<Receipt>, receipt: Receipt) -> Result<()> {
    replies
        .try_send(receipt)
        .map_err(|_| anyhow::anyhow!("The headless Plan control receiver is unavailable"))
}

#[cfg(test)]
#[tokio::test]
async fn closing_the_host_endpoint_fences_before_observation() {
    let (host, receiver) = StdUnixStream::pair().unwrap();
    let lease = EndLease::new(receiver).unwrap();
    assert!(lease.is_open());
    drop(host);
    assert!(!lease.is_open());
    timeout(WRITE_TIMEOUT, lease.wait_for_end()).await.unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn any_data_on_the_lifetime_socket_permanently_denies_upload() {
    use std::io::Write;

    let (mut host, receiver) = StdUnixStream::pair().unwrap();
    let lease = EndLease::new(receiver).unwrap();
    host.write_all(b"not a lifetime close").unwrap();
    assert!(!lease.is_open());
    timeout(WRITE_TIMEOUT, lease.socket.readable())
        .await
        .unwrap()
        .unwrap();
    let mut buffer = [0; 64];
    assert!(lease.socket.try_read(&mut buffer).unwrap() > 0);
    assert!(!lease.is_open());
}

#[cfg(test)]
#[test]
fn setup_classifies_plan_rejection_separately_from_transient_failures() {
    use freely_llm::ChatGptAuthError as Auth;
    for (status, expected) in [
        (401, BindingFailure::Reconnect),
        (403, BindingFailure::Reconnect),
        (429, BindingFailure::RateLimited),
        (503, BindingFailure::Unavailable),
    ] {
        assert_eq!(
            binding_failure(Auth::CatalogRejected { status }.into()),
            expected
        );
    }
    assert_eq!(
        binding_failure(Auth::SessionExpired.into()),
        BindingFailure::Reconnect
    );
    assert_eq!(
        binding_failure(Auth::Connection.into()),
        BindingFailure::Unavailable
    );
}

#[cfg(test)]
#[test]
fn preparation_requires_exact_revision_and_selected_account_and_model() {
    let selection = ChatGptPlanAnswerSettings {
        account_id: Uuid::new_v4(),
        model_slug: "fixture-exact-model".into(),
    };
    let scope = Scope {
        lease: Uuid::new_v4().into_bytes(),
        revision: [17; 32],
        selected: selection.clone(),
    };
    let mut settings = DesktopSettings::default();
    settings.chatgpt_answer = Some(selection);
    assert!(check_scope(&scope, &settings, Some([17; 32])).is_ok());
    assert!(check_scope(&scope, &settings, None).is_err());
    assert!(check_scope(&scope, &settings, Some([18; 32])).is_err());
    settings.chatgpt_answer.as_mut().unwrap().model_slug = "other".into();
    assert!(check_scope(&scope, &settings, Some([17; 32])).is_err());
    settings.chatgpt_answer = Some(ChatGptPlanAnswerSettings {
        account_id: Uuid::new_v4(),
        model_slug: scope.selected.model_slug.clone(),
    });
    assert!(check_scope(&scope, &settings, Some([17; 32])).is_err());
}

#[cfg(test)]
#[test]
fn a_standalone_role_cannot_authenticate_private_channels() {
    let (_client, data) = StdUnixStream::pair().unwrap();
    let (_host, end) = StdUnixStream::pair().unwrap();
    let (_writer, control) = StdUnixStream::pair().unwrap();
    assert!(
        PlanParent::authenticate_owner_channels(data.into(), end.into(), control.into()).is_err()
    );
}

#[cfg(test)]
#[tokio::test]
async fn inference_drained_does_not_wait_for_durable_auth() {
    let pending = PendingSettingsWork::default();
    let unfinished_rotation = pending.track();
    let (replies, mut observed) = mpsc::channel(2);
    let lease = Uuid::new_v4().into_bytes();
    let retirement =
        tokio::spawn(async move { report_retirement(lease, &replies, &pending).await });
    assert_eq!(
        timeout(WRITE_TIMEOUT, observed.recv()).await.unwrap(),
        Some(Receipt::InferenceDrained { lease })
    );
    assert!(matches!(
        observed.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(unfinished_rotation);
    assert_eq!(
        timeout(WRITE_TIMEOUT, observed.recv()).await.unwrap(),
        Some(Receipt::AuthSettled { lease })
    );
    retirement.await.unwrap().unwrap();
}
