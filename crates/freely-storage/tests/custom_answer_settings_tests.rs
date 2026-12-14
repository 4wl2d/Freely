use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
    CustomAnswerSettings, DesktopSettings, DesktopSettingsStore, GrokBuildAnswerSettings,
    PreferencesError, DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;
use uuid::Uuid;

#[test]
fn custom_answer_canonical_base_preserves_the_api_prefix() {
    for (entered, canonical) in [
        (
            "HTTPS://Example.Test:443/Proxy/Tenant/v1",
            "https://example.test/Proxy/Tenant/v1/",
        ),
        (
            "http://localhost:8765/custom/v1",
            "http://127.0.0.1:8765/custom/v1/",
        ),
        (
            "http://[::1]:8765/custom/v1/",
            "http://[::1]:8765/custom/v1/",
        ),
    ] {
        let endpoint = CustomAnswerEndpoint::new(entered, CustomAnswerAuth::None).unwrap();
        assert_eq!(endpoint.base_url, canonical);
        let url = endpoint.parsed_base().unwrap();
        assert_eq!(
            url.join("chat/completions").unwrap().as_str(),
            format!("{canonical}chat/completions")
        );
    }

    for rejected in [
        "http://example.test/v1",
        "http://192.0.2.1/v1",
        "ftp://example.test/v1",
        "https:example.test/v1",
        "https://user:password@example.test/v1",
        "https://@example.test/v1",
        "https://example.test/v1?token=fixture",
        "https://example.test/v1#fragment",
        "https://example.test/v1\n",
    ] {
        assert_eq!(
            CustomAnswerEndpoint::new(rejected, CustomAnswerAuth::None),
            Err(PreferencesError::InvalidConfiguration),
            "{rejected:?}"
        );
    }
    assert_eq!(
        CustomAnswerEndpoint::new(
            "https://example.test/v1",
            CustomAnswerAuth::ApiKey {
                credential_id: Uuid::nil(),
            },
        ),
        Err(PreferencesError::InvalidConfiguration)
    );
}

#[test]
fn desktop_v1_round_trips_the_exact_exclusive_custom_route() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::OpenAi,
        "previous-model".into(),
    ));
    writer.save(&settings).unwrap();
    let prior: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(prior["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert!(prior.get("customAnswer").is_none());
    settings = store.read_existing().unwrap();
    assert!(settings.custom_answer.is_none());

    let auth = CustomAnswerAuth::new_api_key();
    let credential_id = auth.credential_id().unwrap();
    let endpoint = CustomAnswerEndpoint::new("https://example.test/service/v1", auth).unwrap();
    let selected = CustomAnswerSettings::new(endpoint, "Vendor/Meeting-Model:v1".into()).unwrap();
    settings
        .select_custom_answer(Some(selected.clone()))
        .unwrap();
    assert!(settings.api_answer.is_none());
    writer.save(&settings).unwrap();
    let committed = fs::read(store.file_path()).unwrap();
    let document: Value = serde_json::from_slice(&committed).unwrap();
    assert_eq!(document["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert_eq!(
        document["customAnswer"],
        json!({
            "endpoint": {
                "baseUrl": "https://example.test/service/v1/",
                "auth": {"kind": "apiKey", "credentialId": credential_id},
            },
            "model": "Vendor/Meeting-Model:v1",
        })
    );
    let restored = store.read_existing().unwrap();
    assert_eq!(restored, settings);
    assert_eq!(restored.custom_answer.as_ref(), Some(&selected));

    settings.custom_answer.as_mut().unwrap().model = "Vendor/meeting-model:v1".into();
    assert!(!restored.same_answer_routes(&settings));
    settings.grok_build_answer = Some(GrokBuildAnswerSettings {
        model: "grok-4.7".into(),
    });
    assert!(matches!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    ));
    assert_eq!(fs::read(store.file_path()).unwrap(), committed);
}

#[test]
fn invalid_saved_custom_endpoint_metadata_fails_closed() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let endpoint =
        CustomAnswerEndpoint::new("https://example.test/v1", CustomAnswerAuth::None).unwrap();
    let selected = CustomAnswerSettings::new(endpoint, "fixture-model".into()).unwrap();
    let mut settings = DesktopSettings::default();
    settings
        .select_custom_answer(Some(selected.clone()))
        .unwrap();
    writer.save(&settings).unwrap();
    let committed = fs::read(store.file_path()).unwrap();

    let mut invalid = selected.clone();
    invalid.endpoint.base_url = "https://example.test/v1".into();
    assert!(matches!(
        settings.select_custom_answer(Some(invalid)),
        Err(PreferencesError::InvalidConfiguration)
    ));
    assert_eq!(settings.custom_answer, Some(selected));

    let mut document: Value = serde_json::from_slice(&committed).unwrap();
    document["customAnswer"]["endpoint"]["auth"] = json!({"kind": "none", "apiKey": "inline-key"});
    let mutated = serde_json::to_vec(&document).unwrap();
    fs::write(store.file_path(), &mutated).unwrap();
    assert!(store.read_existing().is_err());
    assert!(writer.save(&settings).is_err());
    assert_eq!(fs::read(store.file_path()).unwrap(), mutated);
}
