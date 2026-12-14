use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, ChatGptAccountRegistration, ChatGptPendingRegistration,
    ChatGptPlanAnswerSettings, ChatGptPlanMetadata, DesktopSettings, DesktopSettingsStore,
    LocalAnswerProfile, LocalAnswerSettings, PreferencesError, DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;
use uuid::Uuid;

const PLAN_SUBJECT: &str = "Account:Tenant/Mixed-Case";
const PLAN_SLUG: &str = "Plan:Publisher/Cafe\u{301}:V1";

fn pending_chatgpt(issued_client_id: &str) -> ChatGptPendingRegistration {
    ChatGptPendingRegistration {
        account_id: Uuid::new_v4(),
        issued_client_id: issued_client_id.into(),
    }
}

fn registered_chatgpt(
    metadata: &mut ChatGptPlanMetadata,
    client: &str,
    subject: &str,
) -> ChatGptAccountRegistration {
    let pending = pending_chatgpt(client);
    metadata.set_pending_registration(pending.clone()).unwrap();
    metadata
        .finish_pending_registration(&pending, subject.to_owned())
        .unwrap()
}

fn selected_plan(account_id: Uuid) -> ChatGptPlanAnswerSettings {
    ChatGptPlanAnswerSettings {
        account_id,
        model_slug: PLAN_SLUG.into(),
    }
}

#[test]
fn chatgpt_pending_registration_is_durable_before_an_answer_can_be_selected() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    writer.save(&settings).unwrap();
    let old_v1: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(old_v1["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert!(old_v1.get("chatgpt").is_none());
    assert!(old_v1.get("chatgptAnswer").is_none());

    let host_id = Uuid::new_v4();
    let pending = pending_chatgpt("oaiapp_Fixture.V1");
    let mut metadata = ChatGptPlanMetadata::new(host_id).unwrap();
    metadata.set_pending_registration(pending.clone()).unwrap();
    settings.chatgpt = Some(metadata);
    writer.save(&settings).unwrap();
    let pending_json: Value =
        serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(
        pending_json["chatgpt"],
        json!({
            "hostId": host_id,
            "pendingRegistration": {
                "accountId": pending.account_id,
                "issuedClientId": "oaiapp_Fixture.V1",
            },
        }),
    );
    assert!(pending_json.get("chatgptAnswer").is_none());
    let mut reopened = store.read_existing().unwrap();
    let saved = reopened.chatgpt.as_ref().unwrap();
    assert_eq!(saved.host_id(), host_id);
    assert_eq!(saved.pending_registration(), Some(&pending));
    assert!(saved.accounts().is_empty());
    assert!(saved.account(pending.account_id).is_none());
    assert_eq!(
        reopened.select_chatgpt_answer(Some(selected_plan(pending.account_id))),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert!(reopened.chatgpt_answer.is_none());

    let account = reopened
        .chatgpt
        .as_mut()
        .unwrap()
        .finish_pending_registration(&pending, PLAN_SUBJECT.into())
        .unwrap();
    assert_eq!(account.account_id, pending.account_id);
    assert_eq!(account.issued_client_id, pending.issued_client_id);
    assert_eq!(account.subject, PLAN_SUBJECT);
    reopened
        .select_chatgpt_answer(Some(selected_plan(account.account_id)))
        .unwrap();
    writer.save(&reopened).unwrap();
    let saved = store.read_existing().unwrap();
    assert_eq!(saved, reopened);
    let document: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(document["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert_eq!(document["chatgpt"]["hostId"], json!(host_id));
    assert!(document["chatgpt"].get("pendingRegistration").is_none());
    assert_eq!(
        document["chatgpt"]["accounts"][0],
        json!({
            "accountId": account.account_id,
            "issuedClientId": "oaiapp_Fixture.V1",
            "subject": PLAN_SUBJECT,
        }),
    );
    assert_eq!(
        document["chatgptAnswer"],
        json!({"accountId": account.account_id, "modelSlug": PLAN_SLUG}),
    );
    assert_eq!(
        saved.chatgpt_answer.unwrap().model_slug.as_bytes(),
        PLAN_SLUG.as_bytes()
    );
    assert!(saved.chatgpt.unwrap().pending_registration().is_none());
}

#[test]
fn chatgpt_stale_operations_cannot_rewrite_or_remove_the_pending_registration() {
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let first = pending_chatgpt("oaiapp_earlier");
    let current = pending_chatgpt("oaiapp_current");
    metadata.set_pending_registration(first.clone()).unwrap();
    metadata.cancel_pending_registration(&first).unwrap();
    metadata.set_pending_registration(current.clone()).unwrap();

    assert_eq!(
        metadata.set_pending_registration(first.clone()),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert!(matches!(
        metadata.finish_pending_registration(&first, PLAN_SUBJECT.into()),
        Err(PreferencesError::InvalidConfiguration)
    ));
    let wrong_issued_client = ChatGptPendingRegistration {
        account_id: current.account_id,
        issued_client_id: first.issued_client_id.clone(),
    };
    assert_eq!(
        metadata.cancel_pending_registration(&wrong_issued_client),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert_eq!(metadata.pending_registration(), Some(&current));
    assert!(metadata.accounts().is_empty());
    metadata.cancel_pending_registration(&current).unwrap();
    assert!(metadata.pending_registration().is_none());
}

#[test]
fn chatgpt_keeps_distinct_issued_clients_for_one_verified_subject() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let first = registered_chatgpt(&mut metadata, "oaiapp_Case-A", PLAN_SUBJECT);
    let second = registered_chatgpt(&mut metadata, "oaiapp_Case-B", PLAN_SUBJECT);
    assert_ne!(first.account_id, second.account_id);
    let mut settings = DesktopSettings::default();
    settings.chatgpt = Some(metadata);
    settings
        .select_chatgpt_answer(Some(selected_plan(second.account_id)))
        .unwrap();
    writer.save(&settings).unwrap();

    let saved = store.read_existing().unwrap();
    let metadata = saved.chatgpt.unwrap();
    assert_eq!(metadata.accounts().len(), 2);
    assert_eq!(metadata.account(first.account_id), Some(&first));
    assert_eq!(metadata.account(second.account_id), Some(&second));
    assert_eq!(saved.chatgpt_answer.unwrap().account_id, second.account_id);
}

#[test]
fn chatgpt_selection_requires_explicit_switch_away_from_other_answer_routes() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let account = registered_chatgpt(&mut metadata, "oaiapp_fixture", PLAN_SUBJECT);
    let plan = selected_plan(account.account_id);
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "gpt-fixture".into());
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "local-fixture".into(),
    };

    for (local, api) in [(Some(local), None), (None, Some(api))] {
        let mut settings = DesktopSettings::default();
        settings.chatgpt = Some(metadata.clone());
        settings.local_answer = local.clone();
        settings.api_answer = api.clone();
        settings.select_chatgpt_answer(None).unwrap();
        assert_eq!(
            settings.select_chatgpt_answer(Some(selected_plan(Uuid::new_v4()))),
            Err(PreferencesError::InvalidConfiguration),
        );
        assert!(settings.chatgpt_answer.is_none());
        assert_eq!(settings.local_answer, local);
        assert_eq!(settings.api_answer, api);

        writer.save(&settings).unwrap();
        let before = fs::read(store.file_path()).unwrap();
        settings.chatgpt_answer = Some(plan.clone());
        assert_eq!(
            writer.save(&settings),
            Err(PreferencesError::InvalidConfiguration)
        );
        assert_eq!(fs::read(store.file_path()).unwrap(), before);

        settings.select_chatgpt_answer(Some(plan.clone())).unwrap();
        assert!(settings.local_answer.is_none());
        assert!(settings.api_answer.is_none());
        writer.save(&settings).unwrap();
        assert_eq!(
            store.read_existing().unwrap().chatgpt_answer,
            Some(plan.clone())
        );
    }
}

#[test]
fn desktop_store_rejects_invalid_plan_records_and_unknown_secret_fields() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let account = registered_chatgpt(&mut metadata, "oaiapp_fixture", PLAN_SUBJECT);
    let pending = pending_chatgpt("oaiapp_pending");
    metadata.set_pending_registration(pending.clone()).unwrap();
    let mut settings = DesktopSettings::default();
    settings.chatgpt = Some(metadata);
    settings
        .select_chatgpt_answer(Some(selected_plan(account.account_id)))
        .unwrap();
    writer.save(&settings).unwrap();
    let valid: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();

    for (pointer, key) in [
        ("/chatgpt", "password"),
        ("/chatgpt/pendingRegistration", "nonce"),
        ("/chatgpt/accounts/0", "accessToken"),
        ("/chatgptAnswer", "refreshToken"),
    ] {
        let mut document = valid.clone();
        document.pointer_mut(pointer).unwrap()[key] = json!("synthetic-inline-secret");
        let bytes = serde_json::to_vec(&document).unwrap();
        fs::write(store.file_path(), &bytes).unwrap();
        assert_eq!(
            store.read_existing(),
            Err(PreferencesError::CorruptConfiguration)
        );
        assert_eq!(
            writer.save(&settings),
            Err(PreferencesError::CorruptConfiguration)
        );
        assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
    }

    for (pointer, value) in [
        ("/chatgpt/hostId", json!(Uuid::nil())),
        ("/chatgptAnswer/accountId", json!(pending.account_id)),
        ("/chatgptAnswer/modelSlug", json!("plan\nmodel")),
        ("/chatgpt/accounts/0/issuedClientId", json!("")),
        (
            "/chatgpt/pendingRegistration/accountId",
            json!(account.account_id),
        ),
        (
            "/chatgpt/pendingRegistration/issuedClientId",
            json!(account.issued_client_id),
        ),
        (
            "/chatgpt/accounts",
            json!([
                valid["chatgpt"]["accounts"][0].clone(),
                valid["chatgpt"]["accounts"][0].clone()
            ]),
        ),
    ] {
        let mut document = valid.clone();
        *document.pointer_mut(pointer).unwrap() = value;
        fs::write(store.file_path(), serde_json::to_vec(&document).unwrap()).unwrap();
        assert_eq!(
            store.read_existing(),
            Err(PreferencesError::InvalidConfiguration),
            "{pointer}",
        );
    }
}
