use super::{
    settings::PlanSettings, ChatGptPlanVaultFactory, DesktopChatGptPlan, DesktopChatGptPlanError,
    DesktopChatGptSignInChoice, PresentedRegistration,
};
use freely_llm::{
    ChatGptPlanSignOut, ChatGptPlanVault, ChatGptPlanVaultError, SharedRequestBudget,
};
use freely_storage::{
    ChatGptAccountRegistration, ChatGptPendingRegistration, ChatGptPlanAnswerSettings,
    DesktopSettings, DesktopSettingsStore, InterfaceLanguage, LocalAnswerProfile,
    LocalAnswerSettings,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use uuid::Uuid;

const SUBJECT: &str = "account:verified-fixture";
const MODEL: &str = "plan:Cafe\u{301}/v1";

fn settings(path: &Path) -> PlanSettings {
    PlanSettings::new(DesktopSettingsStore::new(path))
}

fn pending(client_id: &str) -> ChatGptPendingRegistration {
    ChatGptPendingRegistration {
        account_id: Uuid::new_v4(),
        issued_client_id: client_id.into(),
    }
}

fn attach(settings: &PlanSettings, host_id: Uuid, client_id: &str) -> ChatGptAccountRegistration {
    let issued = pending(client_id);
    settings.persist_issued(host_id, issued.clone()).unwrap();
    settings.attach(host_id, &issued, SUBJECT.into()).unwrap()
}

fn edit_saved(path: &Path, edit: impl FnOnce(&mut DesktopSettings)) {
    let store = DesktopSettingsStore::new(path);
    let mut writer = store.open_writer().unwrap();
    let mut current = store.read_existing().unwrap();
    edit(&mut current);
    writer.save(&current).unwrap();
}

fn local_route() -> LocalAnswerSettings {
    LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "local-fixture".into(),
    }
}

#[derive(Clone)]
struct FakePlanVault(Arc<Mutex<Option<Vec<u8>>>>);

impl ChatGptPlanVault for FakePlanVault {
    fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), ChatGptPlanVaultError> {
        *self.0.lock().unwrap() = Some(record.to_vec());
        Ok(())
    }
}

#[tokio::test]
async fn begin_persists_and_reuses_an_installation_id_without_opening_a_browser() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    assert!(!store.file_path().exists());
    let vault_factory: ChatGptPlanVaultFactory =
        Arc::new(|_| panic!("the pre-browser registration stage must not open a credential vault"));

    let mut runtime = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(temp.path()),
        vault_factory.clone(),
    )
    .unwrap();
    let attempt = runtime
        .begin(DesktopChatGptSignInChoice::NewAccount)
        .await
        .unwrap();

    let saved = store.read_existing().unwrap().chatgpt.unwrap();
    assert!(saved.pending_registration().is_none());
    assert!(saved.accounts().is_empty());
    let first_url = attempt.authorization_url();
    assert_eq!(first_url.host_str(), Some("auth.openai.com"));
    let expected_host = format!("urn:uuid:{}", saved.host_id());
    assert!(
        first_url
            .query_pairs()
            .any(|(key, value)| key == "ext_agent_host_id"
                && value.as_ref() == expected_host.as_str())
    );
    drop(attempt);
    drop(runtime);

    let mut reopened =
        DesktopChatGptPlan::new(DesktopSettingsStore::new(temp.path()), vault_factory).unwrap();
    let next = reopened
        .begin(DesktopChatGptSignInChoice::NewAccount)
        .await
        .unwrap();
    assert!(
        next.authorization_url()
            .query_pairs()
            .any(|(key, value)| key == "ext_agent_host_id"
                && value.as_ref() == expected_host.as_str())
    );
    assert_eq!(store.read_existing().unwrap().chatgpt.unwrap(), saved);
}

#[test]
fn a_new_writer_preserves_pending_registration_and_rejects_stale_callbacks() {
    let temp = TempDir::new().unwrap();
    let first_writer = settings(temp.path());
    let second_writer = settings(temp.path());
    let host_id = first_writer.installation().unwrap().host_id();
    let first = pending("oaiapp_first");
    let next = pending("oaiapp_next");
    first_writer.persist_issued(host_id, first.clone()).unwrap();

    let reopened = second_writer.installation().unwrap();
    assert_eq!(reopened.host_id(), host_id);
    assert_eq!(reopened.pending_registration(), Some(&first));
    assert!(matches!(
        second_writer.persist_issued(host_id, next.clone()),
        Err(DesktopChatGptPlanError::PendingExists)
    ));
    second_writer.cancel_pending(host_id, &first).unwrap();
    second_writer.persist_issued(host_id, next.clone()).unwrap();
    assert!(matches!(
        first_writer.attach(host_id, &first, SUBJECT.into()),
        Err(DesktopChatGptPlanError::PendingMissing)
    ));
    assert!(matches!(
        first_writer.cancel_pending(host_id, &first),
        Err(DesktopChatGptPlanError::PendingMissing)
    ));

    let current = first_writer.snapshot().unwrap().chatgpt.unwrap();
    assert_eq!(current.pending_registration(), Some(&next));
    assert!(current.accounts().is_empty());
    let account = second_writer
        .attach(host_id, &next, SUBJECT.into())
        .unwrap();
    assert_eq!(account.account_id, next.account_id);
    assert_eq!(account.issued_client_id, next.issued_client_id);
}

#[tokio::test]
async fn resuming_requires_the_displayed_installation_and_pending_account() {
    let temp = TempDir::new().unwrap();
    let writer = settings(temp.path());
    let host = writer.installation().unwrap().host_id();
    let shown = pending("oaiapp_shown");
    writer.persist_issued(host, shown.clone()).unwrap();
    let presented = PresentedRegistration::displayed(&writer.snapshot().unwrap()).unwrap();
    let mut plan = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(temp.path()),
        Arc::new(|_| panic!("a browser handoff must not open the vault")),
    )
    .unwrap();
    let attempt = plan
        .begin(DesktopChatGptSignInChoice::ResumePending)
        .await
        .unwrap();
    assert!(attempt
        .authorization_url()
        .query_pairs()
        .any(|(key, value)| key == "client_id" && value == shown.issued_client_id));
    drop(attempt);

    for (installation, registration) in [
        (Uuid::new_v4(), shown.clone()),
        (host, pending("oaiapp_shown")),
        (
            host,
            ChatGptPendingRegistration {
                issued_client_id: "oaiapp_other".into(),
                ..shown.clone()
            },
        ),
    ] {
        edit_saved(temp.path(), |settings| {
            let mut metadata = freely_storage::ChatGptPlanMetadata::new(installation).unwrap();
            metadata.set_pending_registration(registration).unwrap();
            settings.chatgpt = Some(metadata);
        });
        assert!(matches!(
            presented.clone().resume(&mut plan).await,
            Err(DesktopChatGptPlanError::SelectionChanged)
        ));
    }
}

#[tokio::test]
async fn stale_resume_preserves_the_current_callback_and_pending_account() {
    let temp = TempDir::new().unwrap();
    let writer = settings(temp.path());
    let host = writer.installation().unwrap().host_id();
    let shown = pending("oaiapp_first");
    writer.persist_issued(host, shown.clone()).unwrap();
    let stale = PresentedRegistration::displayed(&writer.snapshot().unwrap()).unwrap();

    // The same installation can issue a replacement before an old click arrives.
    writer.cancel_pending(host, &shown).unwrap();
    let replacement = pending("oaiapp_next");
    writer.persist_issued(host, replacement.clone()).unwrap();
    let current = PresentedRegistration::displayed(&writer.snapshot().unwrap()).unwrap();
    let mut plan = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(temp.path()),
        Arc::new(|_| panic!("a browser handoff must not open the vault")),
    )
    .unwrap();
    let _attempt = current.clone().resume(&mut plan).await.unwrap();
    let active = plan.sign_in_generation.unwrap();
    assert!(matches!(
        stale.clone().resume(&mut plan).await,
        Err(DesktopChatGptPlanError::SelectionChanged)
    ));
    assert_eq!(plan.sign_in_generation, Some(active));
    assert!(matches!(
        stale.discard(&mut plan),
        Err(DesktopChatGptPlanError::PendingMissing)
    ));
    assert_eq!(plan.sign_in_generation, Some(active));
    assert_eq!(
        plan.registrations()
            .unwrap()
            .unwrap()
            .pending_registration(),
        Some(&replacement)
    );
    current.discard(&mut plan).unwrap();
    assert!(plan.sign_in_generation.is_none());
    assert!(plan
        .registrations()
        .unwrap()
        .unwrap()
        .pending_registration()
        .is_none());
}

#[test]
fn verified_plan_retires_only_the_credential_scope_it_replaced() {
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
        CustomAnswerSettings,
    };

    let temp = TempDir::new().unwrap();
    let settings = settings(temp.path());
    let host_id = settings.installation().unwrap().host_id();
    let account = attach(&settings, host_id, "oaiapp_fixture");
    let api = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "fixture".into());
    edit_saved(temp.path(), |current| {
        current.api_answer = Some(api.clone())
    });
    let reviewed = settings.snapshot().unwrap();
    assert!(settings
        .select_verified(&reviewed, host_id, &account, String::new())
        .is_err());
    assert_eq!(settings.snapshot().unwrap().api_answer, Some(api.clone()));

    let committed = settings
        .select_verified(&reviewed, host_id, &account, MODEL.into())
        .unwrap();
    assert_eq!(committed.retired_api, Some(api));
    assert!(committed.retired_custom.is_none());
    let saved = settings.snapshot().unwrap();
    assert!(saved.api_answer.is_none());
    assert_eq!(saved.chatgpt_answer.unwrap().model_slug, MODEL);

    for auth in [CustomAnswerAuth::new_api_key(), CustomAnswerAuth::None] {
        let custom = CustomAnswerSettings::new(
            CustomAnswerEndpoint::new("https://example.invalid/v1", auth).unwrap(),
            "fixture".into(),
        )
        .unwrap();
        edit_saved(temp.path(), |current| {
            current.select_custom_answer(Some(custom.clone())).unwrap()
        });
        let reviewed = settings.snapshot().unwrap();
        let committed = settings
            .select_verified(&reviewed, host_id, &account, MODEL.into())
            .unwrap();
        assert!(committed.retired_api.is_none());
        assert_eq!(
            committed.retired_custom,
            custom.endpoint.auth.credential_id().map(|_| custom)
        );
        assert!(settings.snapshot().unwrap().custom_answer.is_none());
    }
}

#[test]
fn verified_plan_selection_compares_the_route_and_preserves_unrelated_edits() {
    let temp = TempDir::new().unwrap();
    let settings = settings(temp.path());
    let host_id = settings.installation().unwrap().host_id();
    let account = attach(&settings, host_id, "oaiapp_fixture");
    let before_local = settings.snapshot().unwrap();
    let local = local_route();
    edit_saved(temp.path(), |current| {
        current.local_answer = Some(local.clone())
    });

    assert!(matches!(
        settings.select_verified(&before_local, host_id, &account, MODEL.into()),
        Err(DesktopChatGptPlanError::SelectionChanged)
    ));
    let reviewed = settings.snapshot().unwrap();
    assert_eq!(reviewed.local_answer.as_ref(), Some(&local));
    assert!(reviewed.chatgpt_answer.is_none());

    edit_saved(temp.path(), |current| {
        current.interface_language = InterfaceLanguage::Russian
    });
    settings
        .select_verified(&reviewed, host_id, &account, MODEL.into())
        .unwrap();
    let selected = settings.snapshot().unwrap();
    assert_eq!(selected.interface_language, InterfaceLanguage::Russian);
    assert!(selected.local_answer.is_none());
    assert!(selected.api_answer.is_none());
    let plan = selected.chatgpt_answer.unwrap();
    assert_eq!(plan.account_id, account.account_id);
    assert_eq!(plan.model_slug.as_bytes(), MODEL.as_bytes());
}

#[tokio::test]
async fn runtime_opens_only_the_selected_plan_vault_and_locally_disconnects_a_fenced_grant() {
    let temp = TempDir::new().unwrap();
    let settings = settings(temp.path());
    let host_id = settings.installation().unwrap().host_id();
    let account = attach(&settings, host_id, "oaiapp_fixture");
    edit_saved(temp.path(), |current| {
        current.local_answer = Some(local_route())
    });

    let vault = FakePlanVault(Arc::new(Mutex::new(Some(
        serde_json::to_vec(&json!({
            "version": 1,
            "registration": {
                "host_id": host_id,
                "client_id": &account.issued_client_id,
                "subject": &account.subject,
            },
            "state": {"phase": "refreshing"},
        }))
        .unwrap(),
    ))));
    let requested_ids = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(temp.path()),
        Arc::new({
            let vault = vault.clone();
            let requested_ids = requested_ids.clone();
            move |id| {
                requested_ids.lock().unwrap().push(id);
                Ok(Box::new(vault.clone()) as Box<dyn ChatGptPlanVault>)
            }
        }),
    )
    .unwrap();
    let budget = Arc::new(SharedRequestBudget::default());
    assert!(matches!(
        runtime.resume_selected_provider(None, budget.clone()).await,
        Err(DesktopChatGptPlanError::SelectionMissing)
    ));
    assert!(runtime.resume(Uuid::new_v4()).is_err());
    assert!(requested_ids.lock().unwrap().is_empty());
    assert_eq!(
        settings.snapshot().unwrap().local_answer,
        Some(local_route())
    );

    let reviewed = settings.snapshot().unwrap();
    settings
        .select_verified(&reviewed, host_id, &account, MODEL.into())
        .unwrap();
    let stale_selection = freely_storage::ChatGptPlanAnswerSettings {
        account_id: account.account_id,
        model_slug: "different-model".into(),
    };
    assert!(matches!(
        runtime
            .resume_selected_provider(Some(&stale_selection), budget.clone())
            .await,
        Err(DesktopChatGptPlanError::SelectionChanged)
    ));
    assert!(requested_ids.lock().unwrap().is_empty());
    assert!(matches!(
        runtime.resume(account.account_id),
        Err(DesktopChatGptPlanError::SignInRequired)
    ));
    assert!(matches!(
        runtime.resume_selected_provider(None, budget).await,
        Err(DesktopChatGptPlanError::SignInRequired)
    ));
    assert!(matches!(
        runtime.disconnect(account.account_id).await,
        Ok(ChatGptPlanSignOut::LocalOnly)
    ));
    let requests = requested_ids.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|id| *id == account.account_id));

    let after = settings.snapshot().unwrap();
    assert!(after.chatgpt_answer.is_none());
    assert!(after.local_answer.is_none());
    assert!(after.api_answer.is_none());
    assert_eq!(
        after.chatgpt.unwrap().account(account.account_id),
        Some(&account)
    );
    let protected: Value = serde_json::from_slice(&vault.load().unwrap().unwrap()).unwrap();
    assert_eq!(protected["state"], json!({"phase":"signed_out"}));
}

fn nonrenewable_grant(
    root: &Path,
    expired: bool,
) -> (DesktopChatGptPlan, ChatGptAccountRegistration) {
    use std::time::{SystemTime, UNIX_EPOCH};

    let settings = settings(root);
    let host_id = settings.installation().unwrap().host_id();
    let account = attach(&settings, host_id, "oaiapp_short");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let expiry = if expired { now - 1 } else { now + 50 };
    let record = json!({
        "version": 1,
        "registration": {
            "host_id": host_id,
            "client_id": &account.issued_client_id,
            "subject": &account.subject,
        },
        "state": {"phase":"active","grant":{
            "access_token":"fixture-only",
            "id_token":"fixture-id",
            "id_nonce":"fixture-nonce",
            "identity_binding":{"audience":&account.issued_client_id},
            "lifetime":{"received_at": now - 120, "expires_at":expiry},
            "scopes":["resource.invoke","chatgpt.tokens.use.direct"],
            "approved":true
        }}
    });
    let vault = FakePlanVault(Arc::new(Mutex::new(Some(
        serde_json::to_vec(&record).unwrap(),
    ))));
    let owner = DesktopChatGptPlan::new(
        DesktopSettingsStore::new(root),
        Arc::new(move |_| Ok(Box::new(vault.clone()))),
    )
    .unwrap();
    (owner, account)
}

#[test]
fn withdrawal_deselects_the_plan_and_keeps_the_registration_for_reconnect() {
    let root = TempDir::new().unwrap();
    let (mut owner, account) = nonrenewable_grant(root.path(), false);
    let before = owner.settings.snapshot().unwrap();
    let host = before.chatgpt.as_ref().unwrap().host_id();
    owner
        .settings
        .select_verified(&before, host, &account, MODEL.into())
        .unwrap();
    owner.withdraw_plan_use(account.account_id).unwrap();
    let after = owner.settings.snapshot().unwrap();
    assert!(after.chatgpt_answer.is_none());
    assert_eq!(after.chatgpt, before.chatgpt);
    assert!(
        !owner
            .account_profile(account.account_id)
            .unwrap()
            .plan_use_approved
    );
}

#[tokio::test]
async fn nonrenewable_grants_stay_usable_until_expiry_and_then_require_sign_in() {
    for expired in [false, true] {
        let root = TempDir::new().unwrap();
        let (mut owner, account) = nonrenewable_grant(root.path(), expired);
        owner.resume(account.account_id).unwrap();
        let plan = &owner.open.as_ref().unwrap().plan;
        assert_eq!(super::refresh_due(plan).unwrap(), expired);
        assert_eq!(
            owner.check_account_grant(account.account_id).await.is_err(),
            expired
        );
        let profile = owner.account_profile(account.account_id);
        if expired {
            assert!(matches!(
                profile,
                Err(DesktopChatGptPlanError::SignInRequired)
            ));
        } else {
            assert!(profile.unwrap().plan_use_approved);
        }
    }
}

#[test]
fn disconnect_metadata_does_not_clear_another_selected_account() {
    let temp = TempDir::new().unwrap();
    let settings = settings(temp.path());
    let host_id = settings.installation().unwrap().host_id();
    let first = attach(&settings, host_id, "oaiapp_first");
    let second = attach(&settings, host_id, "oaiapp_second");
    settings
        .select_verified(
            &settings.snapshot().unwrap(),
            host_id,
            &second,
            MODEL.into(),
        )
        .unwrap();

    settings.clear_account_selection(host_id, &first).unwrap();
    assert_eq!(
        settings.snapshot().unwrap().chatgpt_answer,
        Some(ChatGptPlanAnswerSettings {
            account_id: second.account_id,
            model_slug: MODEL.into(),
        }),
    );
}
