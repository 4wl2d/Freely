use super::editor::{fits_label_column, search_label, PAGE_SIZE};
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
fn a_key_left_in_keychain_names_no_item_to_delete() {
    // The previous item can share its Keychain name with the key in use,
    // and another route may have replaced this one.
    let mut api = ApiAnswers::new(None);
    api.warn_about_retired_key();
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        let (_, copy) = controls::status_text(&api, language).unwrap();
        assert!(!copy.contains("Freely”"), "{copy}");
        assert!(!copy.contains("model"), "{copy}");
        assert!(!copy.contains("модель"), "{copy}");
        assert!(
            copy.contains("Freely no longer uses it")
                || copy.contains("Freely его больше не использует"),
            "{copy}"
        );
    }
}

#[test]
fn an_old_key_is_removed_only_after_the_question_and_only_when_known() {
    let old = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "old".into());
    let warned = |old: Option<ApiAnswerSettings>| {
        let mut api = ApiAnswers::new(None);
        api.status = Status::RetirementWarning { old, again: false };
        api
    };
    // Another connection's key cannot be named here, so nothing is offered.
    let mut api = ApiAnswers::new(None);
    api.warn_about_retired_key();
    assert!(api.old_key().is_none());
    api.removing = true;
    assert!(!api.removing_old_key());
    api.remove_old_key(api.revision, |_| panic!("no item is known"));
    assert!(matches!(
        api.status,
        Status::RetirementWarning { old: None, .. }
    ));

    // Without the question, or from a stale one, nothing is deleted.
    let mut api = warned(Some(old.clone()));
    api.remove_old_key(api.revision, |_| panic!("not asked"));
    api.removing = true;
    api.remove_old_key(api.revision.wrapping_add(1), |_| panic!("stale"));
    assert!(!api.removing);
    assert_eq!(api.old_key(), Some(&old));

    // The answered question deletes exactly the previous item.
    api.removing = true;
    assert!(api.removing_old_key());
    let mut removed = None;
    api.remove_old_key(api.revision, |item| {
        removed = Some(item.clone());
        true
    });
    assert!(removed.is_some_and(|item| item.same_credential(&old)));
    assert!(matches!(api.status, Status::OldKeyRemoved));
    assert!(api.old_key().is_none());

    // A failed retry keeps the warning and the offer, and says so.
    let mut api = warned(Some(old.clone()));
    api.removing = true;
    api.remove_old_key(api.revision, |_| false);
    assert!(matches!(
        api.status,
        Status::RetirementWarning { again: true, .. }
    ));
    assert_eq!(api.old_key(), Some(&old));
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        let (outcome, copy) = controls::status_text(&api, language).unwrap();
        assert_eq!(outcome, editor::Outcome::Attention);
        assert!(
            copy.contains("Freely doesn't use it") || copy.contains("Freely его не использует")
        );
        let body = controls::remove_old_key_body(&api, language);
        assert!(body.contains("OpenAI"), "{body}");
        api.status = Status::OldKeyRemoved;
        let (outcome, _) = controls::status_text(&api, language).unwrap();
        assert_eq!(outcome, editor::Outcome::Done);
        api.status = Status::RetirementWarning {
            old: Some(old.clone()),
            again: true,
        };
    }
}

#[test]
fn retained_test_button_cannot_submit_a_different_or_offscreen_api_model() {
    let mut api = ApiAnswers::new(None);
    api.models = vec!["one".into(), "two".into()];
    api.selected = Some(1);
    assert_eq!(api.reviewed_model(0, 1), Some("two"));
    assert_eq!(api.reviewed_model(0, 0), None);
    assert_eq!(api.reviewed_model(1, 1), None);
    api.shelf.find("one");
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

#[test]
fn every_catalog_reports_its_page_in_both_languages() {
    use editor::{page_count, page_label};
    assert_eq!(page_count(0), 1);
    assert_eq!(page_count(PAGE_SIZE), 1);
    assert_eq!(page_count(PAGE_SIZE * 2 + 1), 3);
    assert_eq!(
        page_label(1, PAGE_SIZE * 2 + 1, MeetingLanguage::English),
        "Page 2 of 3"
    );
    assert_eq!(
        page_label(1, PAGE_SIZE * 2 + 1, MeetingLanguage::Russian),
        "Страница 2 из 3"
    );
}

#[test]
fn an_exact_name_chooses_a_model_that_the_service_does_not_list() {
    let mut api = ApiAnswers::new(None);
    api.open = true;
    api.models = (0..=PAGE_SIZE)
        .map(|index| format!("model-{index}"))
        .collect();
    api.selected = Some(3);
    let search = api.search(MeetingLanguage::English).unwrap();
    assert!(search.typed.is_empty() && search.editable);
    // A chosen model stays chosen for as long as it is in sight.
    api.find("model");
    assert_eq!(api.selected, Some(3));
    assert_eq!(api.unlisted_name(), Some("model"));
    api.find("model-5");
    assert_eq!((api.selected, api.unlisted_name()), (Some(5), None));
    api.find("tuned:mine");
    assert_eq!(api.selected, None);
    api.use_typed_name();
    assert_eq!(api.reviewed_model(0, PAGE_SIZE + 1), Some("tuned:mine"));
    // Typing on takes it back out of the list.
    api.find("tuned");
    assert_eq!(api.typed_model, None);
    assert_eq!(api.selected, None);
    // More models than fit on a page have the name in theirs, and the row
    // that was pressed is still the one that the test takes.
    api.find("model");
    api.use_typed_name();
    assert_eq!(api.reviewed_model(0, PAGE_SIZE + 1), Some("model"));
    assert_eq!(api.model_in_sight(PAGE_SIZE), None);
    // A short list has no field, and says nothing about names.
    api.find("");
    assert_eq!(api.unlisted_name(), None);
    api.models.truncate(PAGE_SIZE);
    assert!(api.search(MeetingLanguage::English).is_none());
}

#[test]
fn back_names_the_screen_it_returns_to() {
    use editor::Origin;
    assert_eq!(Origin::default(), Origin::Setup);
    use crate::settings_window::SettingsSection;
    for (origin, english, russian) in [
        (Origin::Setup, "Back to setup", "Назад к настройке"),
        (
            Origin::MeetingSetup,
            "Back to meeting setup",
            "Назад к подготовке встречи",
        ),
        (
            Origin::Settings(SettingsSection::AnswerModels),
            "Back to Settings",
            "Назад к настройкам",
        ),
        (
            Origin::Settings(SettingsSection::SoundAndSpeech),
            "Back to Settings",
            "Назад к настройкам",
        ),
    ] {
        assert_eq!(origin.back_label(MeetingLanguage::English), english);
        assert_eq!(origin.back_label(MeetingLanguage::Russian), russian);
    }
    // Only an editor that Settings opened returns to a Settings section.
    assert_eq!(Origin::Setup.settings_section(), None);
    assert_eq!(Origin::MeetingSetup.settings_section(), None);
    assert_eq!(
        Origin::Settings(SettingsSection::SoundAndSpeech).settings_section(),
        Some(SettingsSection::SoundAndSpeech)
    );
    let mut view = crate::preparation::tests::guide_with_local_speech();
    assert_eq!(Origin::of(&view), Origin::Setup);
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(crate::view::welcome::SetupPage::Preparation);
    assert_eq!(Origin::of(&view), Origin::MeetingSetup);
}

#[test]
fn disconnect_asks_first_and_a_stale_question_removes_nothing() {
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "exact".into());
    let mut api = ApiAnswers::new(None);
    assert!(!api.ask_to_disconnect(api.revision), "nothing to remove");
    api = ApiAnswers::new(Some(saved));
    let shown = api.revision;
    assert!(api.ask_to_disconnect(shown));
    // A question painted for an older draft cannot confirm the new one.
    assert!(!api.confirms_disconnect(shown.wrapping_add(1)));
    assert!(
        !api.confirms_disconnect(shown),
        "the question was withdrawn"
    );
    assert!(api.ask_to_disconnect(shown));
    assert!(api.confirms_disconnect(shown));
    assert!(!api.confirms_disconnect(shown), "one question, one removal");
}

#[test]
fn the_key_field_hides_while_a_provider_is_chosen() {
    let mut api = ApiAnswers::new(None);
    api.open = true;
    assert!(api.shows_key_field());
    api.picking = true;
    assert!(!api.shows_key_field());
    api.picking = false;
    api.status = Status::Loading;
    assert!(!api.shows_key_field());
}

#[test]
fn a_label_too_long_for_its_column_stands_over_the_field() {
    for (language, short) in [
        (
            MeetingLanguage::English,
            ["Server address", "Speech language"],
        ),
        (MeetingLanguage::Russian, ["Адрес сервера", "Язык речи"]),
    ] {
        assert!(short.into_iter().all(fits_label_column));
        assert!(fits_label_column(search_label(false, language)));
        // It names both things the field is for, so it is never cut.
        assert!(!fits_label_column(search_label(true, language)));
    }
}
