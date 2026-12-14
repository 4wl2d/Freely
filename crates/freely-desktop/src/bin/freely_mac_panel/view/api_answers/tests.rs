use super::*;
use freely_llm::CredentialStoreError;

struct UnusedVault;

impl CredentialStoring for UnusedVault {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        panic!("Publishing reused metadata must not load a key")
    }

    fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
        panic!("Publishing reused metadata must not write a key")
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        panic!("Publishing reused metadata must not remove a key")
    }
}

#[test]
fn hide_waits_for_api_publication_before_finishing() {
    let mut view = crate::view::tests::active_panel(Default::default());
    let settings = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "test-model".into());
    view.api_answers.as_mut().unwrap().status = Status::Testing;
    assert!(!view.awaiting_save_receipt());
    view.api_answers.as_mut().unwrap().status = Status::Saving(Some(settings));
    assert!(view.awaiting_save_receipt());
    view.api_answers.as_mut().unwrap().status = Status::Saving(None);
    assert!(view.awaiting_save_receipt());
}

#[test]
fn image_test_follows_the_saved_responses_route_and_stops_after_verification() {
    for provider in [ApiAnswerProvider::OpenAi, ApiAnswerProvider::Xai] {
        let saved = ApiAnswerSettings::new(provider, "exact-model".into());
        let mut api = ApiAnswers::new(Some(saved.clone()));
        let revision = api.revision;
        assert_eq!(api.image_probe_target(revision), Some(&saved));
        api.provider = ApiAnswerProvider::Anthropic;
        assert!(api.image_probe_target(revision).is_none());
        api.provider = provider;
        api.models.push("new-model".into());
        assert!(api.image_probe_target(revision).is_none());
        api.reset_draft();
        assert!(api.image_probe_target(revision).is_none());
        assert_eq!(api.image_probe_target(api.revision), Some(&saved));
        assert!(api
            .saved
            .as_mut()
            .unwrap()
            .record_image_input_verification());
        assert!(api.image_probe_target(api.revision).is_none());
    }
}

#[test]
fn verified_reuse_emits_metadata_without_a_staged_credential() {
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "old-fixture".into());
    let mut api = ApiAnswers::new(Some(saved.clone()));
    let draft = DraftCredential::Saved(saved.clone(), Arc::new(UnusedVault));
    let event = api.select_verified_model(draft, "new-fixture".into());
    assert!(
        matches!(event, Some(PanelEvent::ReuseApiAnswerSettings(updated))
        if updated.credential_id == saved.credential_id && updated.provider == saved.provider
            && updated.model == "new-fixture")
    );
    assert!(matches!(api.status, Status::Saving(None)));
    assert_eq!(api.saved, Some(saved));
}

#[test]
fn blank_field_does_not_cross_provider_or_treat_whitespace_as_empty() {
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "old-fixture".into());
    let mut api = ApiAnswers::new(Some(saved));
    assert!(matches!(api.draft_for_key(" \t"), Err(Failure::Key)));
    api.provider = ApiAnswerProvider::Anthropic;
    assert!(matches!(api.draft_for_key(""), Err(Failure::Key)));
}
