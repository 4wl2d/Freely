//! Staged adapter for the separate, headless Plan helper. No executable role
//! is registered until the host owns both descriptors and the typed control.

use super::super::{ChatGptPlanVaultFactory, DesktopChatGptPlan, DesktopChatGptSession};
use super::{owner, write_ready, PlanAdmission, WRITE_TIMEOUT};
use crate::pending_settings::PendingSettingsWork;
use anyhow::{ensure, Context, Result};
use freely_llm::macos_keychain::KeychainInteraction;
use freely_llm::macos_plan_admission::PlanParent;
use freely_llm::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, MacChatGptPlanVault, SharedRequestBudget,
    UploadAdmission,
};
use freely_mac_host::local::{application_directory, DESKTOP_RELEASE};
use freely_storage::{ChatGptPlanAnswerSettings, DesktopSettings, DesktopSettingsStore};
use std::future::{poll_fn, Future};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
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
use uuid::Uuid;

/// The host will carry this scope and Begin on the helper's authenticated
/// control channel. Neither approval changes nor interactive login occur here.
struct PlanScope {
    lease: Uuid,
    revision: [u8; 32],
    selected: ChatGptPlanAnswerSettings,
}

impl PlanScope {
    fn check(&self, settings: &DesktopSettings, revision: Option<[u8; 32]>) -> Result<()> {
        ensure!(
            !self.lease.is_nil()
                && revision == Some(self.revision)
                && settings.chatgpt_answer.as_ref() == Some(&self.selected),
            "The saved ChatGPT plan changed before the meeting"
        );
        Ok(())
    }

    fn read(&self, store: &DesktopSettingsStore) -> Result<DesktopSettings> {
        let (settings, revision) = store.read_with_revision()?;
        self.check(&settings, revision)?;
        Ok(settings)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Receipt {
    HeadlessReady { lease: Uuid },
    Prepared { lease: Uuid, revision: [u8; 32] },
    InferenceDrained { lease: Uuid },
    AuthSettled { lease: Uuid },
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
        self.stream_admitted(request, Arc::new(|| true))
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

/// The future executable role must call this only with its inherited control
/// receiver and descriptor allowlist. It does not launch or own a meeting.
async fn run(
    data: OwnedFd,
    end: OwnedFd,
    scope: PlanScope,
    begin: oneshot::Receiver<Uuid>,
    replies: mpsc::Sender<Receipt>,
) -> Result<()> {
    ensure!(DESKTOP_RELEASE, "Plan owner requires Freely Desktop");
    let (parent, data, end) = PlanParent::authenticate_with_end(data, end)?;
    let end = Arc::new(EndLease::new(end)?);
    data.set_nonblocking(true)?;
    let mut data = UnixStream::from_std(data)?;
    let directory = application_directory()?;
    let store = DesktopSettingsStore::new(&directory);
    scope.read(&store)?;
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
            ready = bind_plan(&parent, &end, &directory, &store, &scope, interaction, &pending) => ready?,
        };
        if !end.is_open() {
            return Ok(());
        }
        parent.check_current()?;
        scope.read(&store)?;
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
                Ok(lease) => (|| {
                    ensure!(lease == scope.lease, "Unexpected Plan Begin");
                    parent.check_current()?;
                    scope.read(&store)?;
                    if end.is_open() {
                        admission.authorize()
                    } else {
                        Ok(false)
                    }
                })(),
                Err(_) => Ok(false),
            },
            result = &mut relay => return result,
        };
        if !matches!(&begin_result, Ok(true)) {
            admission.close();
            let drained = relay.await;
            return begin_result.map(|_| ()).and(drained);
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

async fn report_retirement(
    lease: Uuid,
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
    scope: &PlanScope,
    interaction: Arc<KeychainInteraction>,
    pending: &PendingSettingsWork,
) -> Result<DesktopChatGptSession> {
    let writer = store.open_writer()?;
    let expected = scope.read(store)?;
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
    let mut bind = Box::pin(async move { plan.bind_selected_session(&selection, budget).await });
    // The first poll opens the exact vault while this revision is locked.
    // Keep that lock out of discovery, refresh and catalog network waits.
    let first = poll_fn(|cx| Poll::Ready(bind.as_mut().poll(cx))).await;
    drop(writer);
    let session = match first {
        Poll::Ready(result) => result?,
        Poll::Pending => {
            let lease = pending.track();
            tokio::spawn(async move {
                let _lease = lease;
                bind.await
            })
            .await
            .context("The saved ChatGPT plan binding stopped")??
        }
    };
    Ok(session.with_pending_settings(pending.clone()))
}

fn report(replies: &mpsc::Sender<Receipt>, receipt: Receipt) -> Result<()> {
    replies
        .try_send(receipt)
        .map_err(|_| anyhow::anyhow!("The headless Plan control receiver is unavailable"))
}

#[tokio::test]
async fn closing_the_host_endpoint_fences_before_observation() {
    let (host, receiver) = StdUnixStream::pair().unwrap();
    let lease = EndLease::new(receiver).unwrap();
    assert!(lease.is_open());
    drop(host);
    assert!(!lease.is_open());
    timeout(WRITE_TIMEOUT, lease.wait_for_end()).await.unwrap();
}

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

#[test]
fn preparation_requires_exact_revision_and_selected_account_and_model() {
    let selection = ChatGptPlanAnswerSettings {
        account_id: Uuid::new_v4(),
        model_slug: "fixture-exact-model".into(),
    };
    let scope = PlanScope {
        lease: Uuid::new_v4(),
        revision: [17; 32],
        selected: selection.clone(),
    };
    let mut settings = DesktopSettings::default();
    settings.chatgpt_answer = Some(selection);
    assert!(scope.check(&settings, Some([17; 32])).is_ok());
    assert!(scope.check(&settings, None).is_err());
    assert!(scope.check(&settings, Some([18; 32])).is_err());
    settings.chatgpt_answer.as_mut().unwrap().model_slug = "other".into();
    assert!(scope.check(&settings, Some([17; 32])).is_err());
    settings.chatgpt_answer = Some(ChatGptPlanAnswerSettings {
        account_id: Uuid::new_v4(),
        model_slug: scope.selected.model_slug.clone(),
    });
    assert!(scope.check(&settings, Some([17; 32])).is_err());
}

#[tokio::test]
async fn a_standalone_adapter_cannot_publish_headless_readiness() {
    let (_client, data) = StdUnixStream::pair().unwrap();
    let (_host, end) = StdUnixStream::pair().unwrap();
    let (_authorizer, begin) = oneshot::channel();
    let (replies, mut observed) = mpsc::channel(4);
    let scope = PlanScope {
        lease: Uuid::new_v4(),
        revision: [17; 32],
        selected: ChatGptPlanAnswerSettings {
            account_id: Uuid::new_v4(),
            model_slug: "fixture-model".into(),
        },
    };
    assert!(run(data.into(), end.into(), scope, begin, replies)
        .await
        .is_err());
    assert_eq!(observed.recv().await, None);
}

#[tokio::test]
async fn inference_drained_does_not_wait_for_durable_auth() {
    let pending = PendingSettingsWork::default();
    let unfinished_rotation = pending.track();
    let (replies, mut observed) = mpsc::channel(2);
    let lease = Uuid::new_v4();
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
