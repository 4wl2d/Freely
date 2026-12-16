use super::*;
use freely_llm::CredentialStoreError;

#[tokio::test]
async fn missing_saved_key_is_not_reported_as_a_catalog_or_model_problem() {
    for provider in ApiAnswerProvider::ALL {
        let saved = ApiAnswerSettings::new(provider, "fixture".into());
        let draft = DraftCredential::Saved(saved, Arc::new(InMemoryCredentialStore::default()));
        let result = check_connection(provider, draft, ConnectionCheck::Catalog).await;
        assert!(
            matches!(
                result,
                Finished::Error(Failure::Connection(Issue::KeyUnavailable))
            ),
            "{provider:?}"
        );
    }
}

#[test]
fn only_rejection_of_the_selected_key_blocks_the_saved_route() {
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "exact".into());
    let mut view = crate::preparation::tests::guide_with_local_speech();
    let api = view.api_answers.as_mut().unwrap();
    api.saved = Some(saved.clone());
    api.status = Status::Loading;
    api.credentials = Some(DraftCredential::Entered(Arc::default()));
    api.failed(Failure::Connection(Issue::Authentication));
    assert!(api.credentials.is_none());
    assert!(view.has_answer_connection());

    let api = view.api_answers.as_mut().unwrap();
    api.status = Status::Testing;
    api.models = vec!["other".into(), "exact".into()];
    api.selected = Some(0);
    api.credentials = Some(DraftCredential::Saved(saved.clone(), Arc::new(UnusedVault)));
    api.failed(Failure::Connection(Issue::Permission));
    assert!(!api.rejected());
    api.failed(Failure::Connection(Issue::Unreachable));
    assert!(!api.rejected());
    api.failed(Failure::Connection(Issue::Authentication));
    assert!(api.credentials.is_none());
    assert!(api.models.is_empty());
    let previous_revision = api.revision;
    *api = api.reload(Some(saved.clone()));
    assert_ne!(previous_revision, api.revision);
    assert!(!api
        .reload(Some(ApiAnswerSettings::new(
            saved.provider,
            saved.model.clone()
        )))
        .rejected());
    assert!(view.answer_access_denied());
    assert!(!view.has_answer_connection());
    assert_eq!(view.answer_route_selection().api_answer, Some(saved));
    crate::preparation::tests::check_rejected_route(view);
}

#[test]
fn a_meeting_rejection_is_applied_on_exit_only_to_the_owned_selection() {
    use freely_mac_host::protocol::{SessionSnapshot, SessionStatus};
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "exact".into());
    let mut view = crate::view::tests::active_panel(Default::default());
    view.api_answers.as_mut().unwrap().saved = Some(saved.clone());
    let failure = SessionSnapshot {
        status: SessionStatus::Failed,
        answer_access_denied: true,
        ..Default::default()
    };
    view.update_session(true, failure.clone());
    assert!(
        view.has_answer_connection(),
        "the current session can retry"
    );
    view.update_session(false, failure.clone());
    assert!(view.answer_access_denied());

    let replacement = ApiAnswerSettings::new(saved.provider, saved.model);
    view.api_answers = Some(ApiAnswers::new(Some(replacement)));
    view.update_session(false, failure.clone());
    assert!(
        view.has_answer_connection(),
        "ignore repeated idle snapshots"
    );

    let prep = view.preparation.as_mut().unwrap();
    prep.submitting = true;
    prep.transcription_only = true;
    view.update_session(false, failure.clone());
    assert!(
        view.has_answer_connection(),
        "speech cannot reject the answer key"
    );

    let prep = view.preparation.as_mut().unwrap();
    prep.submitting = true;
    prep.transcription_only = false;
    view.update_session(false, failure);
    assert!(
        view.answer_access_denied(),
        "a failed account setup during start is actionable"
    );
}

#[test]
fn temporary_catalog_failure_keeps_the_replacement_key_until_explicit_reset() {
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "previous".into());
    let mut api = ApiAnswers::new(Some(saved));
    let Ok(DraftCredential::Entered(fresh)) = api.draft_for_key("synthetic-new") else {
        panic!("expected an entered draft");
    };
    api.credentials = Some(DraftCredential::Entered(fresh.clone()));
    api.status = Status::Loading;
    api.failed(Failure::Connection(Issue::Unreachable));
    assert!(
        matches!(api.draft_for_key(""), Ok(DraftCredential::Entered(key)) if Arc::ptr_eq(&key, &fresh))
    );
    api.reset_draft();
    assert!(api.credentials.is_none());
    assert!(matches!(api.draft_for_key(""), Err(Failure::Key)));
    assert!(api.image_probe_target(api.revision).is_none());
}

#[test]
fn retained_test_button_cannot_submit_a_different_or_offscreen_api_model() {
    let mut api = ApiAnswers::new(None);
    api.models = vec!["one".into(), "two".into()];
    api.selected = Some(1);
    assert_eq!(api.reviewed_model(0, 1), Some("two"));
    assert_eq!(api.reviewed_model(0, 0), None);
    assert_eq!(api.reviewed_model(1, 1), None);
    api.page = 1;
    assert_eq!(api.reviewed_model(0, 1), None);
}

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
fn reloading_image_metadata_does_not_restore_rejected_text_access() {
    let mut settings = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
    let mut api = ApiAnswers::new(Some(settings.clone()));
    api.reject_saved();
    assert!(settings.record_image_input_verification());
    assert!(api.reload(Some(settings)).rejected());
    api.status = Status::DurabilityWarning;
    assert!(api.requires_reload());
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
    api.expected.api_answer = Some(saved.clone());
    let draft = DraftCredential::Saved(saved.clone(), Arc::new(UnusedVault));
    let event = api.select_verified_model(draft, "new-fixture".into());
    assert!(
        matches!(event, Some(PanelEvent::PublishApiAnswer { expected, selection: ApiAnswerSelection::Reuse(updated) })
        if expected.api_answer.as_ref() == Some(&saved) && updated.credential_id == saved.credential_id && updated.provider == saved.provider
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
