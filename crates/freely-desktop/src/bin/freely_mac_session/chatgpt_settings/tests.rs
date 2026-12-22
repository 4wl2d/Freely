use super::*;
use std::future::pending;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::oneshot;

fn save_pending(
    store: &DesktopSettingsStore,
    host: Uuid,
    client: &str,
) -> freely_storage::ChatGptPendingRegistration {
    use freely_storage::{ChatGptPendingRegistration, ChatGptPlanMetadata};
    let mut plan = ChatGptPlanMetadata::new(host).unwrap();
    let registration = ChatGptPendingRegistration {
        account_id: Uuid::new_v4(),
        issued_client_id: client.into(),
    };
    plan.set_pending_registration(registration.clone()).unwrap();
    let mut saved = store.read_existing().unwrap();
    saved.chatgpt = Some(plan);
    store.open_writer().unwrap().save(&saved).unwrap();
    registration
}

#[tokio::test]
async fn untrusted_build_does_not_offer_sign_in_or_consume_a_plan_sample() {
    struct StopAfterReply(mpsc::Sender<Input>, Vec<u8>);
    impl Write for StopAfterReply {
        fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
            self.1.extend_from_slice(frame);
            self.0.try_send(Input::Command(Command::Close)).unwrap();
            Ok(frame.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    for command in [
        Command::BeginNewAccount,
        Command::RequestKeychainAccess {
            account_id: Uuid::new_v4().to_string(),
        },
        Command::CancelPending,
        Command::Disconnect {
            account_id: Uuid::new_v4().to_string(),
        },
        Command::VerifyAndSelect {
            account_id: Uuid::new_v4().to_string(),
            model_slug: "fixture".into(),
        },
    ] {
        let owner = DesktopChatGptPlan::new(
            DesktopSettingsStore::new(root.path()),
            Arc::new(|_| panic!("Untrusted settings must not open the plan vault")),
        )
        .unwrap();
        let (sender, commands) = mpsc::channel(2);
        sender.try_send(Input::Command(command)).unwrap();
        let mut output = StopAfterReply(sender, Vec::new());
        serve(
            owner,
            &store,
            &KeychainInteraction::default(),
            commands,
            &mut output,
        )
        .await
        .unwrap();
        assert!(matches!(
            read_message::<Event>(&mut output.1.as_slice()).unwrap(),
            Some(Event::Failed {
                message: WireFailure::SignedBuildRequired
            })
        ));
        assert!(!store.file_path().exists());
    }
}

#[tokio::test]
async fn a_stale_registration_action_cannot_discard_or_resume_a_replacement() {
    for command in [Command::CancelPending, Command::ResumePending] {
        let temp = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(temp.path());
        let mut owner = DesktopChatGptPlan::new(
            DesktopSettingsStore::new(temp.path()),
            Arc::new(|_| panic!("a stale operation must not open a vault")),
        )
        .unwrap();
        let host = Uuid::new_v4();
        save_pending(&store, host, "oaiapp_shown");
        let mut presented = None;
        assert!(matches!(
            inspect(&store, &mut presented),
            Ok(Event::State {
                registration_pending: true,
                ..
            })
        ));
        let replacement = save_pending(&store, host, "oaiapp_replacement");
        let result = execute(&mut owner, &store, command, presented).await;
        let current = store.read_existing().unwrap().chatgpt.unwrap();
        assert_eq!(current.pending_registration(), Some(&replacement));
        assert!(matches!(
            result,
            Err(Failure(WireFailure::SelectionChanged))
        ));
    }
}

#[test]
fn inspection_does_not_project_registration_details_into_the_panel() {
    let temp = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let host = Uuid::new_v4();
    let shown = save_pending(&store, host, "oaiapp_visible");
    let mut presented = None;
    let Ok(event) = inspect(&store, &mut presented) else {
        panic!("fixture inspection failed")
    };
    let presented = presented.unwrap();
    assert!(Some(presented) == PresentedRegistration::displayed(&store.read_existing().unwrap()));
    let serialized = serde_json::to_string(&event).unwrap();
    assert!(!serialized.contains(&host.to_string()));
    assert!(!serialized.contains(&shown.account_id.to_string()));
    assert!(!serialized.contains(&shown.issued_client_id));
}

#[tokio::test]
async fn removing_a_registration_requires_a_matching_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut owner = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(temp.path()),
        Arc::new(|_| panic!("removing a pending registration must not open a vault")),
    )
    .unwrap();
    save_pending(&store, Uuid::new_v4(), "oaiapp_current");
    assert!(matches!(
        execute(&mut owner, &store, Command::CancelPending, None).await,
        Err(Failure(WireFailure::SelectionChanged))
    ));
    let mut presented = None;
    assert!(inspect(&store, &mut presented).is_ok());
    assert!(matches!(
        execute(&mut owner, &store, Command::CancelPending, presented).await,
        Ok(Reply::Event(Event::Cancelled))
    ));
    assert!(store
        .read_existing()
        .unwrap()
        .chatgpt
        .unwrap()
        .pending_registration()
        .is_none());
}

#[test]
fn plan_rejections_reach_the_panel_without_server_details() {
    use freely_llm::{ChatGptAuthError as Auth, ChatGptPlanError as Plan, LlmError};
    use DesktopChatGptPlanError as Error;

    for (error, expected) in [
        (
            Error::Authentication(Auth::CatalogRejected { status: 401 }),
            WireFailure::SignInRequired,
        ),
        (
            Error::Authentication(Auth::CatalogRejected { status: 403 }),
            WireFailure::AccessDenied,
        ),
        (
            Error::Authentication(Auth::CatalogRejected { status: 503 }),
            WireFailure::Connection,
        ),
        (
            Error::Authentication(Auth::CatalogRejected { status: 429 }),
            WireFailure::RateLimited,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::Unauthorized { status: 401 })),
            WireFailure::SignInRequired,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::Unauthorized { status: 403 })),
            WireFailure::AccessDenied,
        ),
        (Error::Authentication(Auth::Denied), WireFailure::Denied),
        (
            Error::Authentication(Auth::ClientRejected),
            WireFailure::ClientRejected,
        ),
        (
            Error::Authentication(Auth::InvalidIdentity),
            WireFailure::InvalidIdentity,
        ),
        (
            Error::Provider(Plan::ModelUnavailable),
            WireFailure::ModelUnavailable,
        ),
        (Error::VerificationFailed, WireFailure::VerificationFailed),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::TimedOut)),
            WireFailure::TimedOut,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::Interrupted)),
            WireFailure::VerificationFailed,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::Rejected { status: 400 })),
            WireFailure::RequestRejected,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::MalformedStream)),
            WireFailure::MalformedStream,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::ProviderFailure)),
            WireFailure::GenerationFailed,
        ),
    ] {
        let Failure(message) = Failure::from(error);
        assert!(message == expected);
    }
}

#[test]
fn typed_plan_failures_keep_the_original_json_strings_across_nested_adapters() {
    use freely_llm::{
        ChatGptAuthError as Auth, ChatGptPlanError as Plan, ChatGptPlanStateError as State,
        ChatGptPlanVaultError, LlmError,
    };
    use DesktopChatGptPlanError as Error;
    for (error, expected) in [
        (Error::SignInRequired, WireFailure::SignInRequired),
        (Error::SelectionChanged, WireFailure::SelectionChanged),
        (Error::Vault(ChatGptPlanVaultError), WireFailure::Vault),
        (Error::Stored(State::Vault), WireFailure::Vault),
        (
            Error::Stored(State::ReauthorizationRequired),
            WireFailure::ReauthorizationRequired,
        ),
        (
            Error::Authentication(Auth::InvalidGrant),
            WireFailure::InvalidGrant,
        ),
        (
            Error::Authentication(Auth::Connection),
            WireFailure::Connection,
        ),
        (
            Error::Authentication(Auth::CallbackUnavailable),
            WireFailure::CallbackUnavailable,
        ),
        (
            Error::Stored(State::Authentication(Auth::SessionExpired)),
            WireFailure::SessionExpired,
        ),
        (
            Error::Provider(Plan::Account(Auth::PlanPermissionMissing)),
            WireFailure::PermissionMissing,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::Account(
                Auth::PlanApprovalRequired,
            ))),
            WireFailure::ApprovalRequired,
        ),
        (
            Error::Response(LlmError::ChatGptPlan(Plan::RateLimited {
                retry_after: None,
            })),
            WireFailure::RateLimited,
        ),
    ] {
        let old = serde_json::json!({"failed": {"message": error.to_string()}});
        let Failure(message) = Failure::from(error);
        assert!(message == expected);
        assert_eq!(
            serde_json::to_value(Event::Failed { message }).unwrap(),
            old
        );
    }
}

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
        let mut presented = None;
        let (_, result) = tokio::join!(
            control,
            wait_for(
                operation,
                &mut commands,
                &store,
                &mut presented,
                &mut output,
                true
            )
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
        Some(Event::Failed {
            message: WireFailure::CatalogTooLarge
        })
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
    let mut presented = None;
    let (_, result) = tokio::join!(
        control,
        wait_for(
            operation,
            &mut commands,
            &store,
            &mut presented,
            &mut output,
            false
        )
    );
    assert!(matches!(result.unwrap(), Outcome::Close));
    assert!(output.is_empty());
}

#[tokio::test]
async fn channel_loss_drains_a_started_transaction_but_never_starts_a_queued_one() {
    let directory = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(directory.path());
    for in_flight in [true, false] {
        let (sender, mut commands) = mpsc::channel(1);
        let (start, started) = oneshot::channel();
        let (finish, finished) = oneshot::channel();
        let mut committed = false;
        let mut output = Vec::new();
        let operation = async {
            let _ = start.send(());
            finished.await.unwrap();
            committed = true;
        };
        let control = async move {
            if in_flight {
                started.await.unwrap();
            }
            drop(sender);
            tokio::task::yield_now().await;
            let _ = finish.send(());
        };
        let mut presented = None;
        let (_, result) = tokio::join!(
            biased;
            control,
            wait_for(operation, &mut commands, &store, &mut presented, &mut output, false)
        );
        assert!(matches!(result.unwrap(), Outcome::Close));
        assert_eq!(committed, in_flight);
        assert!(output.is_empty());
    }
}
