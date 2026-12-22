use super::editor::PAGE_SIZE as MODELS_PER_PAGE;
use super::*;
use freely_storage::DesktopSettings;

#[test]
fn denied_custom_key_cannot_become_ready_by_reloading_or_changing_the_draft() {
    let saved = CustomAnswerSettings::new(
        CustomAnswerEndpoint::new(
            "https://fixture.invalid/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap(),
        "exact".into(),
    )
    .unwrap();
    let mut panel = CustomAnswers::new(Some(saved.clone()));
    let auth = || {
        check_failure(
            freely_llm::LlmError::CustomAnswer(freely_llm::CompatibleChatError::Unauthorized {
                status: 401,
            }),
            Failure::Catalogue,
        )
    };
    panel.failed(auth());
    assert!(
        !panel.rejected(),
        "a replacement draft is not the saved key"
    );
    panel.checking_saved = true;
    panel.failed(Failure::Connection(Issue::Unreachable));
    assert!(!panel.rejected());
    panel.failed(auth());
    let restored = panel.reload(Some(saved.clone()));
    assert!(restored.rejected());
    assert_ne!(restored.revision, panel.revision);
    let mut replaced = saved;
    replaced.endpoint.auth = CustomAnswerAuth::new_api_key();
    assert!(!restored.reload(Some(replaced)).rejected());
}

#[test]
fn test_confirmation_is_single_use_and_pins_the_exact_model_and_endpoint() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::None).unwrap();
    let settings = CustomAnswerSettings::new(endpoint.clone(), "Vendor/Exact-ID".into()).unwrap();
    let mut panel = CustomAnswers::new(None);
    panel.revision = 10;
    panel.status = Status::Reviewing(Box::new(Review {
        route: PreparedRoute {
            endpoint,
            key: None,
        },
        settings: settings.clone(),
    }));
    assert!(panel.take_review(9).is_none());
    let review = panel.take_review(10).unwrap();
    assert_eq!(review.settings, settings);
    assert_eq!(review.route.endpoint, settings.endpoint);
    assert!(panel.take_review(10).is_none());
}

#[test]
fn hide_waits_for_a_save_receipt_only_after_submission() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
            .unwrap();
    let settings = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
    for staged in [None, Some(endpoint)] {
        let mut panel = CustomAnswers::new(None);
        panel.expected = Some(AnswerRouteSelection::from_settings(
            &DesktopSettings::default(),
        ));
        panel.status = Status::Verifying(Box::new(settings.clone()));
        assert!(!panel.awaiting_save_receipt());
        // Back and Escape cancel a test, but wait for a save: Settings,
        // which may have opened the editor, stays closed until its result.
        assert!(panel.can_go_back());
        assert!(panel.begin_save(Some(settings.clone()), staged).is_some());
        assert!(panel.awaiting_save_receipt());
        assert!(!panel.can_go_back());
    }
}

#[test]
fn a_closing_save_deletes_its_staged_key_only_on_definite_rejection() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
            .unwrap();
    let staged = Some(&endpoint);
    let committed = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
    for result in [
        Err(ApiAnswerSettingsFailure::Rejected(
            "Panel is closing".into(),
        )),
        Err(ApiAnswerSettingsFailure::SelectionChanged),
    ] {
        assert_eq!(rejected_staged_key(staged, &result), staged);
        assert!(rejected_staged_key(None, &result).is_none());
    }
    for result in [
        Ok(CustomAnswerSettingsUpdate {
            saved: Some(committed.clone()),
            retired_api_answer: None,
            retired_custom_answer: None,
            durability_warning: false,
        }),
        Ok(CustomAnswerSettingsUpdate {
            saved: Some(committed),
            retired_api_answer: None,
            retired_custom_answer: None,
            durability_warning: true,
        }),
        Err(ApiAnswerSettingsFailure::PublicationUnknown(
            "fixture".into(),
        )),
    ] {
        assert!(rejected_staged_key(staged, &result).is_none());
    }
}

#[test]
fn a_new_server_starts_with_an_api_key_and_a_saved_one_keeps_its_mode() {
    assert!(initial_authentication(None) == Authentication::ApiKey);
    let saved = |auth| {
        CustomAnswerSettings::new(
            CustomAnswerEndpoint::new("https://fixture.invalid/v1", auth).unwrap(),
            "exact".into(),
        )
        .unwrap()
    };
    assert!(initial_authentication(Some(&saved(CustomAnswerAuth::None))) == Authentication::NoKey);
    assert!(
        initial_authentication(Some(&saved(CustomAnswerAuth::new_api_key())))
            == Authentication::ApiKey
    );
}

#[test]
fn the_model_in_the_field_is_marked_and_comes_first() {
    let mut catalogue = Catalogue {
        endpoint: CustomAnswerEndpoint::new("https://fixture.invalid/v1", CustomAnswerAuth::None)
            .unwrap(),
        models: (0..MODELS_PER_PAGE * 2 + 3)
            .map(|index| format!("model-{index}"))
            .collect(),
        shelf: Shelf::default(),
        chosen: None,
    };
    catalogue.choose(&format!("model-{}", MODELS_PER_PAGE * 2 + 1));
    assert_eq!(catalogue.chosen, Some(MODELS_PER_PAGE * 2 + 1));
    let rows = |catalogue: &Catalogue| catalogue.shelf.shown(&catalogue.models).rows;
    assert_eq!(rows(&catalogue)[0], MODELS_PER_PAGE * 2 + 1);
    let before = rows(&catalogue);
    catalogue.choose("unlisted");
    assert_eq!(catalogue.chosen, None);
    assert_eq!(rows(&catalogue), before, "an unlisted model moves nothing");
}

#[test]
fn disconnecting_a_server_needs_the_current_question() {
    let saved = CustomAnswerSettings::new(
        CustomAnswerEndpoint::new("https://fixture.invalid/v1", CustomAnswerAuth::None).unwrap(),
        "exact".into(),
    )
    .unwrap();
    let mut panel = CustomAnswers::new(Some(saved));
    let revision = panel.revision;
    assert!(!panel.confirms_disconnect(revision), "nothing was asked");
    panel.ask_to_disconnect(revision);
    assert!(!panel.confirms_disconnect(revision.wrapping_add(1)));
    panel.ask_to_disconnect(revision);
    assert!(panel.confirms_disconnect(revision));
    assert!(!panel.confirms_disconnect(revision));
    let mut empty = CustomAnswers::new(None);
    empty.ask_to_disconnect(empty.revision);
    assert!(!empty.confirms_disconnect(empty.revision));
}

#[test]
fn an_unused_key_can_be_removed_from_the_page_that_names_it() {
    let key =
        CustomAnswerEndpoint::new("https://fixture.invalid/v1", CustomAnswerAuth::None).unwrap();
    let mut panel = CustomAnswers::new(None);
    let revision = panel.revision;
    panel.remove_unused_key(revision, |_| panic!("no key is known"));
    panel.status = Status::UnusedKey {
        key: Some(key.clone()),
        again: false,
    };
    panel.remove_unused_key(revision.wrapping_add(1), |_| panic!("an old button"));
    panel.remove_unused_key(revision, |_| false);
    assert!(matches!(
        panel.status,
        Status::UnusedKey { again: true, .. }
    ));
    panel.remove_unused_key(revision, |asked| *asked == key);
    assert!(matches!(panel.status, Status::KeyRemoved));
    assert!(
        !panel.settled(),
        "the result is read before the page closes"
    );
}

#[test]
fn a_problem_is_told_beside_the_field_it_is_about() {
    for (failure, part) in [
        (Failure::Address, Part::Address),
        (Failure::Connection(Issue::Unreachable), Part::Address),
        (Failure::Key, Part::Key),
        (Failure::Authentication, Part::Key),
        (Failure::ModelUnavailable, Part::Model),
        (Failure::Verification, Part::Model),
        (Failure::Vault, Part::Settings),
        (Failure::Changed, Part::Settings),
    ] {
        assert_eq!(failure.part(), part);
    }
}

#[test]
fn a_refusal_names_what_the_form_sent() {
    let told = |panel: &CustomAnswers| {
        controls::status_label(panel, MeetingLanguage::English).map(|(part, _, copy)| (part, copy))
    };
    let refused = |authentication| {
        let mut panel = CustomAnswers::new(None);
        panel.authentication = Some(authentication);
        panel.status = Status::Error(Failure::Connection(Issue::Authentication));
        told(&panel).expect("a refusal is said")
    };
    let (part, copy) = refused(Authentication::NoKey);
    assert_eq!(part, Part::Key);
    assert!(copy.contains("wants a key"), "{copy}");
    let (part, copy) = refused(Authentication::ApiKey);
    assert_eq!(part, Part::Key);
    assert!(!copy.contains("wants a key"), "{copy}");
}

#[test]
fn a_refused_saved_server_is_named_only_while_the_form_shows_it() {
    let saved = CustomAnswerSettings::new(
        CustomAnswerEndpoint::new("https://fixture.invalid/v1", CustomAnswerAuth::None).unwrap(),
        "exact".into(),
    )
    .unwrap();
    let mut panel = CustomAnswers::new(Some(saved));
    panel.reject_saved();
    panel.authentication = Some(Authentication::NoKey);
    let (part, _, copy) =
        controls::status_label(&panel, MeetingLanguage::English).expect("the refusal");
    assert_eq!(part, Part::Key);
    assert!(copy.contains("wants a key"), "{copy}");
    // The person now enters a key, which nobody refused.
    panel.authentication = Some(Authentication::ApiKey);
    assert!(controls::status_label(&panel, MeetingLanguage::English).is_none());
}

#[test]
fn another_model_answers_only_a_problem_with_the_model() {
    let mut status = Status::Error(Failure::Verification);
    status.settle_model();
    assert!(matches!(status, Status::Editing));
    for kept in [Failure::Address, Failure::Key, Failure::Vault] {
        let mut status = Status::Error(kept);
        status.settle_model();
        assert!(matches!(status, Status::Error(_)));
    }
    let mut status = Status::Reload;
    status.settle_model();
    assert!(matches!(status, Status::Reload));
}

#[test]
fn a_refused_saved_key_is_not_offered_for_keeping() {
    let saved = CustomAnswerSettings::new(
        CustomAnswerEndpoint::new(
            "https://fixture.invalid/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap(),
        "exact".into(),
    )
    .unwrap();
    let mut panel = CustomAnswers::new(Some(saved));
    let keep = controls::key_note(&panel, MeetingLanguage::English);
    assert!(keep.contains("Leave this empty"), "{keep}");
    panel.reject_saved();
    let note = controls::key_note(&panel, MeetingLanguage::English);
    assert!(!note.contains("Leave this empty"), "{note}");
}

#[test]
fn the_form_waits_for_its_first_empty_field() {
    let endpoint = CustomAnswerEndpoint::new(
        "https://fixture.invalid/v1",
        CustomAnswerAuth::new_api_key(),
    )
    .unwrap();
    let address = endpoint.base_url.clone();
    let mut panel = CustomAnswers::new(None);
    panel.authentication = Some(Authentication::ApiKey);
    assert_eq!(panel.missing(" ", true, "model"), Some(Field::Route));
    assert_eq!(panel.missing(&address, false, ""), Some(Field::Key));
    assert_eq!(panel.missing(&address, true, " "), Some(Field::Model));
    assert_eq!(panel.missing(&address, true, "model"), None);
    // The check says what is wrong with an address that is there.
    assert_eq!(panel.missing("no address", false, ""), None);

    // A key that was entered for one address is no key for another.
    panel.staged = Some(PreparedRoute {
        endpoint: endpoint.clone(),
        key: Some(Zeroizing::new("fixture".into())),
    });
    assert_eq!(panel.missing(&address, false, "model"), None);
    let other = "https://other.invalid/v1";
    assert_eq!(panel.missing(other, false, "model"), Some(Field::Key));

    // The saved one serves until a replacement was typed.
    let mut panel = CustomAnswers::new(Some(
        CustomAnswerSettings::new(endpoint, "model".into()).unwrap(),
    ));
    panel.authentication = Some(Authentication::ApiKey);
    assert_eq!(panel.missing(&address, false, "model"), None);
    assert_eq!(panel.missing(other, false, "model"), Some(Field::Key));
    panel.use_saved_key = false;
    assert_eq!(panel.missing(&address, false, "model"), Some(Field::Key));
    panel.authentication = Some(Authentication::NoKey);
    assert_eq!(panel.missing(&address, false, "model"), None);
}

#[test]
fn a_problem_ends_with_the_field_it_was_about() {
    let mut panel = CustomAnswers::new(None);
    panel.open = true;
    let mut settles = |failure, field| {
        panel.status = Status::Error(failure);
        panel.typed_in(field);
        matches!(panel.status, Status::Editing)
    };
    assert!(settles(Failure::Address, Field::Route));
    assert!(!settles(Failure::Address, Field::Model));
    assert!(settles(Failure::Key, Field::Key));
    assert!(settles(Failure::Key, Field::Route));
    assert!(settles(Failure::Model, Field::Model));
    assert!(!settles(Failure::Model, Field::Key));
    assert!(!settles(Failure::Vault, Field::Route));
}
