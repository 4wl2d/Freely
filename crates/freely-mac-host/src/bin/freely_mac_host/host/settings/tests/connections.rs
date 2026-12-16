use super::*;
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsUpdate, LocalAnswerSettingsUpdate,
};
use freely_storage::{
    CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings, DesktopSettings,
    GrokBuildAnswerSettings, LocalAnswerProfile,
};

fn save_local_answer(
    store: &DesktopSettingsStore,
    connection: Option<LocalAnswerSettings>,
) -> Result<LocalAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let reviewed = AnswerRouteSelection::from_settings(&store.read_existing().unwrap());
    publish_local_answer(store, &reviewed, connection)
}

fn save_api_answer(
    store: &DesktopSettingsStore,
    selection: ApiAnswerSelection,
) -> Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let reviewed = AnswerRouteSelection::from_settings(&store.read_existing().unwrap());
    publish_api_answer(store, &reviewed, selection)
}

#[test]
fn late_model_checks_and_disconnects_keep_a_newer_answer_route_intact() {
    let (_directory, store) = fixture_store();
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "first".into());
    save_api_answer(&store, ApiAnswerSelection::Replace(Some(api.clone()))).unwrap();
    let reviewed = AnswerRouteSelection::from_settings(&store.read_existing().unwrap());
    let mut updated = api.clone();
    updated.set_model("now-selected".into());
    save_api_answer(&store, ApiAnswerSelection::Reuse(updated)).unwrap();
    let committed = store.read_existing().unwrap();
    for action in [
        ApiAnswerSelection::Reuse(api.clone()),
        ApiAnswerSelection::ConfirmImage(api),
        ApiAnswerSelection::Replace(Some(ApiAnswerSettings::new(
            ApiAnswerProvider::Gemini,
            "stale".into(),
        ))),
        ApiAnswerSelection::Replace(None),
    ] {
        assert_eq!(
            publish_api_answer(&store, &reviewed, action),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        );
    }
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::LmStudio,
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        model: "local".into(),
    };
    assert_eq!(
        publish_local_answer(&store, &reviewed, Some(local.clone())),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    assert_eq!(store.read_existing().unwrap(), committed);

    let expected = AnswerRouteSelection::from_settings(&committed);
    let mut unrelated = committed;
    unrelated.interface_language = InterfaceLanguage::Russian;
    store.open_writer().unwrap().save(&unrelated).unwrap();
    publish_local_answer(&store, &expected, Some(local)).unwrap();
    assert_eq!(
        publish_local_answer(&store, &expected, None),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    let current = store.read_existing().unwrap();
    assert!(current.local_answer.is_some());
    assert_eq!(current.interface_language, InterfaceLanguage::Russian);
}

fn custom_connection(model: &str) -> CustomAnswerSettings {
    CustomAnswerSettings {
        endpoint: CustomAnswerEndpoint::new(
            "https://answers.example.test/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap(),
        model: model.into(),
    }
}

#[test]
fn custom_answer_uses_the_authoritative_route_and_preserves_unrelated_changes() {
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.api_answer = Some(api.clone());
    store.open_writer().unwrap().save(&settings).unwrap();
    let expected = AnswerRouteSelection::from_settings(&settings);

    settings.interface_language = InterfaceLanguage::Russian;
    store.open_writer().unwrap().save(&settings).unwrap();
    let selected = custom_connection("exact-model");
    let receipt = custom_answer::save(
        &store,
        CustomAnswerSettingsRequest {
            expected: expected.clone(),
            proposed: Some(selected.clone()),
        },
    )
    .unwrap();
    assert_eq!(receipt.saved, Some(selected.clone()));
    assert_eq!(receipt.retired_api_answer, Some(api));
    assert!(!receipt.durability_warning);
    let committed = store.read_existing().unwrap();
    assert_eq!(committed.custom_answer, Some(selected));
    assert!(committed.api_answer.is_none());
    assert_eq!(committed.interface_language, InterfaceLanguage::Russian);

    assert_eq!(
        custom_answer::save(
            &store,
            CustomAnswerSettingsRequest {
                expected,
                proposed: Some(custom_connection("stale-model")),
            }
        ),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    assert_eq!(store.read_existing().unwrap(), committed);
}

#[test]
fn retiring_the_custom_route_preserves_a_reused_key_and_leaves_no_fallback() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    let first = custom_connection("first");
    settings.select_custom_answer(Some(first.clone())).unwrap();
    store.open_writer().unwrap().save(&settings).unwrap();

    let replacement = CustomAnswerSettings {
        model: "replacement".into(),
        ..first
    };
    let saved = custom_answer::save(
        &store,
        CustomAnswerSettingsRequest {
            expected: AnswerRouteSelection::from_settings(&settings),
            proposed: Some(replacement.clone()),
        },
    )
    .unwrap();
    assert!(saved.retired_custom_answer.is_none());

    let settings = store.read_existing().unwrap();
    let removed = custom_answer::save(
        &store,
        CustomAnswerSettingsRequest {
            expected: AnswerRouteSelection::from_settings(&settings),
            proposed: None,
        },
    )
    .unwrap();
    assert!(removed.saved.is_none());
    assert_eq!(removed.retired_custom_answer, Some(replacement));
    let settings = store.read_existing().unwrap();
    assert!(settings.same_answer_routes(&DesktopSettings::default()));
    assert_eq!(
        custom_answer::save(
            &store,
            CustomAnswerSettingsRequest {
                expected: AnswerRouteSelection::from_settings(&settings),
                proposed: None,
            }
        ),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
}

#[test]
fn only_a_positive_local_or_api_selection_retires_custom_answer() {
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    let previous = custom_connection("selected");
    settings
        .select_custom_answer(Some(previous.clone()))
        .unwrap();
    store.open_writer().unwrap().save(&settings).unwrap();

    assert!(save_local_answer(&store, None)
        .unwrap()
        .retired_custom_answer
        .is_none());
    assert!(save_api_answer(&store, ApiAnswerSelection::Replace(None))
        .unwrap()
        .retired_custom_answer
        .is_none());
    assert_eq!(store.read_existing().unwrap(), settings);

    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "local-model".into(),
    };
    let receipt = save_local_answer(&store, Some(local.clone())).unwrap();
    assert_eq!(receipt.retired_custom_answer, Some(previous.clone()));
    assert_eq!(store.read_existing().unwrap().local_answer, Some(local));

    store.open_writer().unwrap().save(&settings).unwrap();
    let receipt = save_api_answer(&store, ApiAnswerSelection::Replace(Some(api.clone()))).unwrap();
    assert_eq!(receipt.retired_custom_answer, Some(previous));
    let settings = store.read_existing().unwrap();
    assert!(settings.custom_answer.is_none());
    assert_eq!(settings.api_answer, Some(api));
}

#[test]
fn switching_answer_routes_retires_only_superseded_api_scopes() {
    let first = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::LlamaServer,
        endpoint: LocalAnswerProfile::LlamaServer.default_endpoint().into(),
        model: "local-fixture".into(),
    };
    save_local_answer(&store, Some(local.clone())).unwrap();
    let update = save_api_answer(&store, ApiAnswerSelection::Replace(Some(first.clone()))).unwrap();
    assert!(update.retired_api_answer.is_none());
    assert!(store.read_existing().unwrap().local_answer.is_none());

    let mut updated = first.clone();
    updated.set_model("other-fixture".into());
    let update = save_api_answer(&store, ApiAnswerSelection::Reuse(updated.clone())).unwrap();
    assert!(update.retired_api_answer.is_none());

    let second = ApiAnswerSettings::new(ApiAnswerProvider::Anthropic, "second-fixture".into());
    let update =
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(second.clone()))).unwrap();
    assert_eq!(update.saved, Some(second.clone()));
    assert_eq!(update.retired_api_answer, Some(updated));
    assert!(save_local_answer(&store, None)
        .unwrap()
        .retired_api_answer
        .is_none());
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        Some(second.clone())
    );

    let update = save_local_answer(&store, Some(local.clone())).unwrap();
    assert_eq!(update.retired_api_answer, Some(second));
    assert!(store.read_existing().unwrap().api_answer.is_none());
    assert!(save_api_answer(&store, ApiAnswerSelection::Replace(None))
        .unwrap()
        .retired_api_answer
        .is_none());
    assert_eq!(store.read_existing().unwrap().local_answer, Some(local));
}

#[test]
fn local_and_api_selections_can_replace_a_saved_grok_build_model() {
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::LlamaServer,
        endpoint: LocalAnswerProfile::LlamaServer.default_endpoint().into(),
        model: "local-fixture".into(),
    };
    for select_local in [true, false] {
        let mut settings = DesktopSettings::default();
        let grok = GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        };
        settings
            .select_grok_build_answer(Some(grok.clone()))
            .unwrap();
        store.open_writer().unwrap().save(&settings).unwrap();
        save_local_answer(&store, None).unwrap();
        assert_eq!(store.read_existing().unwrap().grok_build_answer, Some(grok));

        if select_local {
            save_local_answer(&store, Some(local.clone())).unwrap();
        } else {
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(api.clone()))).unwrap();
        }
        let saved = store.read_existing().unwrap();
        assert_eq!(saved.local_answer, select_local.then(|| local.clone()));
        assert_eq!(saved.api_answer, (!select_local).then(|| api.clone()));
        assert!(saved.grok_build_answer.is_none());
    }
}

#[test]
fn xai_image_confirmation_requires_a_separate_probe_on_the_selected_provider() {
    let current = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "selected-image".into());
    let (_directory, store) = fixture_store();
    let mut bundled = current.clone();
    assert!(bundled.record_image_input_verification());
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(bundled))),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));
    save_api_answer(&store, ApiAnswerSelection::Replace(Some(current.clone()))).unwrap();
    let mut other_provider = current.clone();
    other_provider.provider = ApiAnswerProvider::OpenAi;
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::ConfirmImage(other_provider)),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        Some(current.clone())
    );
    let update = save_api_answer(&store, ApiAnswerSelection::ConfirmImage(current)).unwrap();
    assert!(update.saved.unwrap().image_input_verified());
}

#[test]
fn image_confirmation_updates_only_the_exact_current_model_and_credential() {
    let current = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "selected-image".into());
    let (_directory, store) = fixture_store();
    save_api_answer(&store, ApiAnswerSelection::Replace(Some(current.clone()))).unwrap();

    let mut other_model = current.clone();
    other_model.set_model("stale-model".into());
    let other_key = ApiAnswerSettings::new(current.provider, current.model.clone());
    for stale in [other_model, other_key] {
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::ConfirmImage(stale)),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
    }
    let update = save_api_answer(&store, ApiAnswerSelection::ConfirmImage(current)).unwrap();
    assert!(update.retired_api_answer.is_none());
    assert!(store
        .read_existing()
        .unwrap()
        .api_answer
        .unwrap()
        .image_input_verified());
}

#[test]
fn rejected_new_selection_preserves_the_previous_api_scope() {
    let prior = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    save_api_answer(&store, ApiAnswerSelection::Replace(Some(prior.clone()))).unwrap();

    let candidate = ApiAnswerSettings::new(ApiAnswerProvider::Anthropic, "".into());
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(candidate))),
        Err(ApiAnswerSettingsFailure::Rejected(_))
    ));
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        Some(prior.clone())
    );

    let mut referenced_candidate = prior.clone();
    referenced_candidate.model.clear();
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Reuse(referenced_candidate)),
        Err(ApiAnswerSettingsFailure::PublicationUnknown(_))
    ));
    assert_eq!(store.read_existing().unwrap().api_answer, Some(prior));
}

#[test]
fn reuse_cannot_reinstate_a_retired_or_different_provider_scope() {
    let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let (_directory, store) = fixture_store();
    save_api_answer(&store, ApiAnswerSelection::Replace(Some(previous.clone()))).unwrap();

    let mut different_provider = previous.clone();
    different_provider.provider = ApiAnswerProvider::Anthropic;
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Reuse(different_provider)),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(previous.clone()))),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));

    let replacement = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "new-scope".into());
    save_api_answer(
        &store,
        ApiAnswerSelection::Replace(Some(replacement.clone())),
    )
    .unwrap();
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Reuse(previous)),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        Some(replacement.clone())
    );

    save_api_answer(&store, ApiAnswerSelection::Replace(None)).unwrap();
    assert!(matches!(
        save_api_answer(&store, ApiAnswerSelection::Reuse(replacement)),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    ));
    assert!(store.read_existing().unwrap().api_answer.is_none());
}
