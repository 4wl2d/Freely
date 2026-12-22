use super::*;

fn saved() -> LocalAnswerSettings {
    LocalAnswerSettings {
        profile: LocalAnswerProfile::LmStudio,
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        model: "exact".into(),
    }
}

fn listed() -> Option<Catalog> {
    Some(Catalog {
        endpoint: saved().endpoint,
        models: vec!["exact".into()],
    })
}

#[test]
fn back_walks_from_the_models_to_the_first_page() {
    let mut local = LocalAnswers::new(None);
    local.open = true;
    local.catalog = listed();
    for step in [Step::Model, Step::Server] {
        assert_eq!(local.step(), step);
        assert!(local.step_back());
    }
    assert_eq!(local.step(), Step::App);
    assert!(!local.step_back(), "the app is asked first");
}

#[test]
fn back_returns_to_what_is_saved_and_drops_the_draft() {
    let mut local = LocalAnswers::new(Some(saved()));
    local.open = true;
    assert_eq!(local.step(), Step::Connection);
    assert!(!local.step_back());
    local.picking = true;
    local.profile = LocalAnswerProfile::Ollama;
    assert_eq!(local.step(), Step::App);
    assert!(local.step_back());
    assert!(local.profile == LocalAnswerProfile::LmStudio);
    local.addressing = true;
    assert_eq!(local.step(), Step::Server);
    assert!(local.step_back());
    assert_eq!(local.step(), Step::Connection);
    local.catalog = listed();
    let revision = local.revision;
    assert!(local.step_back());
    assert_eq!(local.step(), Step::Connection);
    assert_ne!(
        local.revision, revision,
        "a late answer is not for this page"
    );
}

#[test]
fn an_unconfirmed_save_keeps_the_editor_open_without_other_steps() {
    let mut local = LocalAnswers::new(Some(saved()));
    local.open = true;
    local.status = Status::Saved;
    assert!(local.settled());
    for status in [Status::Reload, Status::DurabilityWarning] {
        local.status = status;
        local.picking = true;
        assert!(!local.settled());
        assert!(!local.step_back());
    }
}

#[test]
fn local_rejection_is_preserved_only_for_the_same_endpoint_and_model() {
    let mut saved = LocalAnswerSettings {
        profile: LocalAnswerProfile::LmStudio,
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        model: "fixture".into(),
    };
    let mut editor = LocalAnswers::new(Some(saved.clone()));
    editor.reject_saved();
    let restored = editor.reload(Some(saved.clone()));
    assert!(restored.rejected());
    assert_ne!(restored.revision, editor.revision);
    saved.endpoint = "http://127.0.0.1:5566".into();
    assert!(!restored.reload(Some(saved)).rejected());
}

#[test]
fn the_first_model_that_can_answer_is_suggested() {
    let models = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let listed = models(&["nomic-embed-text:latest", "qwen3:8b", "gemma3:12b"]);
    assert_eq!(suggested(&listed), Some(1));
    assert_eq!(suggested(&models(&["text-Embedding-3"])), None);
    assert_eq!(suggested(&[]), None);
}

#[test]
fn local_server_outage_explains_the_next_action() {
    let message = freely_desktop::answer_check::Issue::from_error(
        &freely_llm::LocalAnswerError::Network.into(),
    )
    .expect("offline recovery instructions");
    assert!(issue_message(message, false).contains("then try again"));
    assert!(issue_message(message, true).contains("повторите попытку"));
}

#[test]
fn stale_local_verification_does_not_follow_a_different_selection_or_page() {
    let mut editor = LocalAnswers::new(None);
    editor.catalog = Some(Catalog {
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        models: vec!["one".into(), "two".into()],
    });
    editor.selected = Some(1);
    assert_eq!(editor.reviewed_model(0, 1), Some("two"));
    assert_eq!(editor.reviewed_model(0, 0), None);
    assert_eq!(editor.reviewed_model(1, 1), None);
    editor.shelf.find("one");
    assert_eq!(editor.reviewed_model(0, 1), None);
}

#[test]
fn hide_waits_for_local_answer_publication_before_finishing() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.local_answers.as_mut().unwrap().status = Status::Verifying;
    assert!(!view.awaiting_save_receipt());
    view.local_answers.as_mut().unwrap().status = Status::Saving;
    assert!(view.awaiting_save_receipt());
}

#[test]
fn local_failures_name_one_next_step_in_both_languages() {
    use freely_llm::LocalAnswerError as E;
    assert_eq!(Failure::of(&E::InvalidEndpoint), Failure::Address);
    assert_eq!(Failure::of(&E::CloudEnabled), Failure::Cloud);
    assert_eq!(Failure::of(&E::NoAnswer), Failure::Model);
    assert_eq!(
        Failure::of(&E::Rejected { status: 500 }),
        Failure::ServerError(500)
    );
    assert_eq!(
        Failure::of(&E::Rejected { status: 503 }),
        Failure::ServerError(503)
    );
    assert_eq!(
        Failure::of(&E::Rejected { status: 405 }),
        Failure::Refused(405)
    );
    assert_eq!(Failure::of(&E::MalformedStream), Failure::Server);
    assert_eq!(
        Failure::of(&E::Rejected { status: 404 }),
        Failure::NotLoaded
    );
    assert_eq!(Failure::of(&E::Rejected { status: 422 }), Failure::Model);
    assert_eq!(
        Failure::of(&E::Unauthorized { status: 401 }),
        Failure::Access
    );
    assert_eq!(Failure::of(&E::TimedOut), Failure::Unreachable);
    assert_eq!(
        Failure::logged(&freely_llm::LlmError::LocalAnswer(E::RateLimited)),
        Failure::Busy
    );
    for failure in [
        Failure::Start,
        Failure::AddressChanged,
        Failure::Address,
        Failure::Cloud,
        Failure::CloudStatus,
        Failure::Busy,
        Failure::Model,
        Failure::NotLoaded,
        Failure::Access,
        Failure::Unreachable,
        Failure::NoModels,
        Failure::ServerError(503),
        Failure::Refused(405),
        Failure::Server,
        Failure::Save,
    ] {
        let english = failure.message(MeetingLanguage::English);
        let russian = failure.message(MeetingLanguage::Russian);
        assert!(!english.is_empty() && english != russian, "{failure:?}");
        // The raw protocol detail stays in the diagnostic log.
        assert!(!english.contains("HTTP status"), "{failure:?}");
        // A restart is never the advice without saying what went wrong.
        assert!(!english.contains("Restart"), "{failure:?}");
        assert!(!russian.contains("Перезапустите"), "{failure:?}");
    }
    // A server that answered with a status says which, in both languages.
    assert_eq!(
        Failure::ServerError(503).message(MeetingLanguage::English),
        "The local server had an error (HTTP 503). Check its log, then try again."
    );
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        assert!(Failure::ServerError(502)
            .message(language)
            .contains("(HTTP 502)"));
        assert!(Failure::Refused(405)
            .message(language)
            .contains("(HTTP 405)"));
    }
}

#[test]
fn local_disconnect_asks_first_and_ignores_a_stale_question() {
    let saved = LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: LocalAnswerProfile::Ollama.default_endpoint().into(),
        model: "fixture".into(),
    };
    let mut editor = LocalAnswers::new(Some(saved));
    let revision = editor.revision;
    assert!(!editor.confirms_disconnect(revision), "nothing was asked");
    editor.ask_to_disconnect(revision.wrapping_add(1));
    assert!(
        !editor.confirms_disconnect(revision),
        "the button was stale"
    );
    editor.ask_to_disconnect(revision);
    assert!(editor.confirms_disconnect(revision));
    assert!(
        !editor.confirms_disconnect(revision),
        "one question, one removal"
    );
    let mut empty = LocalAnswers::new(None);
    empty.ask_to_disconnect(empty.revision);
    assert!(!empty.confirms_disconnect(empty.revision));
}

#[test]
fn a_saved_local_ai_that_needs_a_reload_is_not_replaced_from_the_ai_step() {
    let mut view = crate::preparation::tests::guide_with_local_speech();
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(crate::view::welcome::SetupPage::Answers);
    view.local_answers = Some(LocalAnswers::new(None));
    view.local_answers.as_mut().unwrap().status = Status::Reload;
    assert!(view.setup_primary_action().is_none());
    // The page still builds, with its disabled primary and reason.
    let prep = view.preparation.as_ref().unwrap();
    drop(crate::preparation::render_guide(prep, &view, None, None));
}

#[test]
fn what_the_app_lacks_is_named_with_the_way_out_and_nothing_else_is() {
    for profile in PROFILES {
        let mut local = LocalAnswers::new(None);
        local.profile = profile;
        for status in [
            Status::Unavailable,
            Status::Error(Failure::NoModels),
            Status::Error(Failure::Cloud),
            Status::Error(Failure::CloudStatus),
        ] {
            local.status = status;
            let english = controls::lacks(&local, MeetingLanguage::English).unwrap();
            let russian = controls::lacks(&local, MeetingLanguage::Russian).unwrap();
            for (title, copy) in [&english, &russian] {
                assert!(title.contains(controls::profile_name(profile)), "{title}");
                assert!(!copy.is_empty());
            }
            assert_ne!(english, russian);
        }
        for status in [
            Status::Idle,
            Status::Loading,
            Status::Error(Failure::Address),
        ] {
            local.status = status;
            assert!(controls::lacks(&local, MeetingLanguage::English).is_none());
        }
    }
}

#[test]
fn another_address_takes_back_what_was_wrong_with_the_last_one() {
    let mut local = LocalAnswers::new(None);
    local.open = true;
    local.addressing = true;
    assert_eq!(local.step(), Step::Server);
    for problem in [Status::Unavailable, Status::Error(Failure::Address)] {
        local.status = problem;
        local.typed_in(Field::Model);
        assert!(!matches!(local.status, Status::Idle));
        local.typed_in(Field::LocalEndpoint);
        assert!(matches!(local.status, Status::Idle));
    }
    // What only a fresh read of the settings can settle stays.
    local.status = Status::Reload;
    local.typed_in(Field::LocalEndpoint);
    assert!(local.requires_reload());
}
