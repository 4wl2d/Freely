use super::*;
use freely_desktop::cloud_speech::recognition_language;
use freely_mac_host::protocol::{MeetingMicrophone, MeetingSystemAudio};
use freely_storage::GoogleCloudSpeechRegion;

fn compatible(url: &str, authentication: Authentication) -> CloudSpeechSettings {
    CloudSpeechSettings::new_openai_compatible(
        CompatibleSpeechEndpoint::new(url, authentication).unwrap(),
        "Provider/ExactModel".into(),
    )
}

fn choices() -> MeetingStart {
    MeetingStart {
        request_id: [1; 16],
        transcription_only: false,
        reviewed_answer: None,
        preparation: MeetingPreparation {
            onboarding_completed: true,
            interface_language: MeetingLanguage::English,
            speech_language: Some("en".into()),
            microphone: MeetingMicrophone::Device {
                uid: "studio-mic".into(),
            },
            system_audio: MeetingSystemAudio::Application {
                bundle_id: "test.meeting".into(),
            },
        },
        context: MeetingStartContext::default(),
    }
}

#[test]
fn a_failed_or_cancelled_replacement_never_verifies_the_old_speech_key() {
    let route = || {
        compatible(
            "http://localhost:8080/Team/audio/transcriptions",
            Authentication::ApiKey,
        )
    };
    let mut panel = CloudSpeechPanel::new(Some(route()));
    let candidate = route();
    assert!(matches!(
        panel.credential_for_probe(&candidate, ""),
        Ok(ProbeCredential::Saved(_))
    ));
    assert!(matches!(
        panel.credential_for_probe(&candidate, "fixture-replacement"),
        Ok(ProbeCredential::Entered(_))
    ));
    panel.probe_failed(Failure::Connection(CloudSpeechError::TimedOut));
    assert!(matches!(
        panel.credential_for_probe(&candidate, ""),
        Err(Failure::ReenterReplacement)
    ));
    let Ok(credential) = panel.credential_for_probe(&candidate, "fixture-second") else {
        panic!("expected a new test key");
    };
    panel.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
        test: TestFile {
            settings: candidate.clone(),
            details: chunked_speech_details(&candidate).unwrap(),
            verified_language: "en".into(),
        },
        credential,
    }));
    drop(panel.take_chunked_probe(panel.revision).unwrap());
    assert!(matches!(
        panel.credential_for_probe(&candidate, ""),
        Err(Failure::ReenterReplacement)
    ));
    assert!(!panel.blocks_start());
    panel.open_selection();
    assert!(matches!(
        panel.credential_for_probe(&candidate, ""),
        Ok(ProbeCredential::Saved(_))
    ));
    assert!(matches!(
        panel.credential_for_probe(&candidate, "malformed key"),
        Err(Failure::Key)
    ));
    assert!(matches!(
        panel.credential_for_probe(&candidate, ""),
        Err(Failure::ReenterReplacement)
    ));
}

fn typed(key: &str) -> Zeroizing<String> {
    Zeroizing::new(key.into())
}

fn entered(credential: Result<ProbeCredential, Failure>) -> Option<String> {
    match credential {
        Ok(ProbeCredential::Entered(key)) => Some(key.to_string()),
        _ => None,
    }
}

#[test]
fn a_typed_speech_key_outlives_a_failed_test_that_was_not_about_it() {
    let route = || CloudSpeechSettings::new(Provider::Deepgram, Region::Global, "nova-3".into());
    let mut panel = CloudSpeechPanel::new(Some(route()));
    let candidate = route();
    assert_eq!(
        entered(panel.take_key(&candidate, typed("fixture-first"))).as_deref(),
        Some("fixture-first")
    );
    for failure in [
        Failure::Connection(CloudSpeechError::TimedOut),
        Failure::Connection(CloudSpeechError::Rejected),
        Failure::Vault,
        Failure::Worker,
    ] {
        panel.probe_failed(failure);
        assert!(panel.holds_key());
        assert_eq!(
            entered(panel.take_key(&candidate, typed(""))).as_deref(),
            Some("fixture-first"),
            "the next test sends the key that was typed"
        );
    }
    assert_eq!(
        entered(panel.take_key(&candidate, typed("fixture-second"))).as_deref(),
        Some("fixture-second"),
        "another key takes its place"
    );
    panel.probe_failed(Failure::Connection(CloudSpeechError::Authentication));
    assert!(!panel.holds_key(), "a refused key is not kept");
    assert!(
        matches!(
            panel.take_key(&candidate, typed("")),
            Err(Failure::ReenterReplacement)
        ),
        "and the saved one does not take its place by itself"
    );
    assert!(entered(panel.take_key(&candidate, typed("malformed key"))).is_none());
    assert!(!panel.holds_key());
}

#[test]
fn a_test_waits_for_the_first_empty_field() {
    let page = |provider, region| {
        let mut panel = CloudSpeechPanel::new(None);
        panel.open = true;
        panel.provider = Some(provider);
        panel.region = region;
        panel
    };
    // Every field from the top is named once those before it are filled.
    let asked = |panel: &CloudSpeechPanel| {
        let mut filled = Vec::new();
        while let Some(field) = panel.missing(
            |field| if filled.contains(&field) { "x" } else { " " }.into(),
            filled.contains(&Field::Key),
        ) {
            filled.push(field);
        }
        filled
    };
    let google = page(
        Provider::GoogleCloudSpeech,
        Region::GoogleCloudSpeech(GoogleCloudSpeechRegion::Global),
    );
    assert_eq!(
        asked(&google),
        [Field::Key, Field::Route, Field::Project, Field::Model]
    );
    assert_eq!(
        asked(&page(Provider::Deepgram, Region::Global)),
        [Field::Key, Field::Model]
    );
    assert_eq!(
        asked(&page(Provider::AzureFast, Provider::AzureFast.regions()[0])),
        [Field::Key, Field::Route]
    );
    let mut own = page(
        Provider::OpenAiCompatibleTranscription,
        Region::CustomEndpoint,
    );
    assert_eq!(asked(&own), [Field::Route, Field::Key, Field::Model]);
    own.authentication = Authentication::NoAuth;
    assert_eq!(asked(&own), [Field::Route, Field::Model]);
}

#[test]
fn a_saved_key_answers_for_the_field_only_at_its_own_address() {
    let url = "http://localhost:8080/Team/audio/transcriptions";
    let mut panel = CloudSpeechPanel::new(Some(compatible(url, Authentication::ApiKey)));
    panel.open = true;
    let missing = |panel: &CloudSpeechPanel, address: &str| {
        let address = address.to_owned();
        panel.missing(
            move |field| match field {
                Field::Route => address.clone(),
                _ => "model".into(),
            },
            false,
        )
    };
    assert_eq!(missing(&panel, url), None);
    assert_eq!(
        missing(&panel, "http://localhost:8080/other/audio/transcriptions"),
        Some(Field::Key)
    );
    // A replacement was typed and taken away again.
    panel.allow_saved_key = false;
    assert_eq!(missing(&panel, url), Some(Field::Key));
    panel.entered_key = Some(typed("fixture-held"));
    assert_eq!(missing(&panel, url), None);
}

#[test]
fn a_problem_ends_with_the_field_it_was_about() {
    let mut panel = CloudSpeechPanel::new(None);
    let mut about = |failure| {
        panel.status = Status::Error(failure);
        [
            Field::Route,
            Field::Key,
            Field::Project,
            Field::Model,
            Field::ApiKey,
        ]
        .into_iter()
        .filter(|field| panel.settles(*field))
        .collect::<Vec<_>>()
    };
    assert_eq!(about(Failure::Key), [Field::Key]);
    assert_eq!(about(Failure::Endpoint), [Field::Route]);
    assert_eq!(about(Failure::Model), [Field::Model]);
    assert_eq!(
        about(Failure::RegionalFields(Provider::GoogleCloudSpeech)),
        [Field::Route, Field::Project, Field::Model]
    );
    assert_eq!(
        about(Failure::AuthenticationRequired),
        [Field::Route, Field::Key]
    );
    // No field settles these, and a saved route stays blocked.
    assert!(about(Failure::InvalidSavedRoute).is_empty());
    assert!(about(Failure::Connection(CloudSpeechError::TimedOut)).is_empty());
}

#[test]
fn a_key_belongs_to_the_address_or_the_project_it_was_entered_for() {
    let mut panel = CloudSpeechPanel::new(None);
    panel.provider = Some(Provider::OpenAiCompatibleTranscription);
    assert!(panel.moves_key(Field::Route));
    assert!(!panel.moves_key(Field::Model));
    panel.provider = Some(Provider::GoogleCloudSpeech);
    assert!(panel.moves_key(Field::Project));
    assert!(
        !panel.moves_key(Field::Route),
        "there it is the speech language"
    );
}

#[test]
fn refused_speech_start_requires_reverification_even_in_transcription_only_mode() {
    use crate::view::welcome::{Action as Guide, SetupPage};
    use freely_desktop::cloud_speech::speech_route_id;
    use freely_mac_host::protocol::{SessionSnapshot, SessionStatus};
    let route =
        || CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "nova-3".into());
    let selected = route();
    let mut view = crate::preparation::tests::guide_with_local_speech();
    view.cloud_speech = CloudSpeechPanel::new(Some(selected.clone()));
    view.activate_welcome(Guide::TranscriptionOnly);
    assert_eq!(view.preparation.as_ref().unwrap().page, SetupPage::Ready);
    assert!(view.can_request_start());
    let denied = SessionSnapshot {
        status: SessionStatus::Stopped,
        transcription_only: true,
        rejected_speech_route: speech_route_id(&selected),
        ..Default::default()
    };
    view.update_session(false, denied.clone());
    assert!(view.can_request_start(), "ignore repeated idle snapshots");
    view.preparation.as_mut().unwrap().submitting = true;
    view.update_session(false, denied.clone());
    assert!(view.cloud_speech.invalid_saved_route());
    assert!(!view.answer_access_denied());
    assert!(!view.can_request_start());
    assert!(view.start_prepared().is_none());
    view.activate_welcome(Guide::ReviewSpeech);
    view.activate_welcome(Guide::ConfirmSpeech);
    assert_eq!(view.preparation.as_ref().unwrap().page, SetupPage::Speech);
    view.cloud_speech = view.cloud_speech.reload(Some(route()));
    view.preparation.as_mut().unwrap().submitting = true;
    view.update_session(false, denied);
    assert!(
        !view.cloud_speech.invalid_saved_route(),
        "a fresh credential owns the replacement"
    );
    view.activate_welcome(Guide::ConfirmSpeech);
    view.activate_welcome(Guide::TranscriptionOnly);
    assert!(view.can_request_start());
}

#[test]
fn a_recreated_panel_inherits_only_its_own_speech_refusal() {
    use crate::view::{PanelView, SavedSettings};
    use freely_desktop::cloud_speech::speech_route_id;
    use freely_mac_host::protocol::{PanelSnapshot, SessionSnapshot, SessionStatus};
    let route = || CloudSpeechSettings::new(Provider::Deepgram, Region::Global, "nova-3".into());
    let selected = route();
    let rejected_speech_route = speech_route_id(&selected);
    let new_panel = |saved, running| {
        PanelView::new(
            &PanelSnapshot::default(),
            SessionSnapshot {
                status: SessionStatus::Stopped,
                rejected_speech_route,
                ..Default::default()
            },
            running,
            None,
            SavedSettings {
                cloud_speech: saved,
                ..Default::default()
            },
            tokio::sync::mpsc::unbounded_channel().0,
        )
    };
    assert!(new_panel(Some(selected.clone()), false)
        .cloud_speech
        .blocks_start());
    assert!(!new_panel(Some(selected), true).cloud_speech.blocks_start());
    assert!(!new_panel(Some(route()), false).cloud_speech.blocks_start());
    assert!(!new_panel(None, false).cloud_speech.blocks_start());
}

#[test]
fn a_service_refusal_is_applied_only_after_the_session_exits() {
    use freely_desktop::cloud_speech::speech_route_id;
    use freely_mac_host::protocol::{SessionSnapshot, SessionStatus};
    let selected = compatible(
        "http://localhost:8080/team/audio/transcriptions",
        Authentication::ApiKey,
    );
    let mut view = crate::view::tests::active_panel(Default::default());
    // The process transition itself needs no microphone or source inventory.
    view.preparation = None;
    view.cloud_speech = CloudSpeechPanel::new(Some(selected.clone()));
    let rejected = SessionSnapshot {
        status: SessionStatus::Stopped,
        rejected_speech_route: speech_route_id(&selected),
        ..Default::default()
    };
    view.update_session(true, rejected.clone());
    assert!(!view.cloud_speech.blocks_start());
    view.update_session(false, rejected);
    assert!(view.cloud_speech.blocks_start());
    let mut retargeted = selected.clone();
    retargeted.compatible_endpoint = Some(
        CompatibleSpeechEndpoint::new(
            "http://localhost:8080/other/audio/transcriptions",
            Authentication::ApiKey,
        )
        .unwrap(),
    );
    assert_ne!(speech_route_id(&selected), speech_route_id(&retargeted));
}

#[test]
fn rejected_saved_speech_credentials_do_not_advance_to_ready() {
    let saved =
        CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "nova-3".into());
    let mut panel = CloudSpeechPanel::new(Some(saved.clone()));
    let denied = Failure::Connection(CloudSpeechError::Authentication);
    panel.probe_failed(denied); // A new, rejected key leaves the old route usable.
    assert!(!panel.blocks_start());
    panel.checking_saved = Some(saved.credential_id);
    panel.probe_failed(Failure::Connection(CloudSpeechError::RateLimited));
    assert!(!panel.blocks_start());
    panel.probe_failed(denied);
    panel.status = Status::Idle; // Editing a different provider is not a successful reconnection.
    assert!(panel.invalid_saved_route());
    assert!(panel.blocks_start());
    let reloaded = panel.reload(Some(saved.clone()));
    assert!(reloaded.blocks_start());
    assert_ne!(reloaded.revision, panel.revision);
    assert!(!reloaded.reload(None).blocks_start());
    assert!(panel
        .prepare_start(choices(), [String::new(), String::new()], Some("en".into()))
        .is_none());
    assert!(!panel.awaiting_consent());
    panel.saved = Some(CloudSpeechSettings::new(
        saved.provider,
        saved.region,
        saved.model,
    ));
    assert!(!panel.blocks_start());
}

#[test]
fn hide_waits_for_speech_publication_before_finishing() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.cloud_speech.status = Status::Verifying;
    assert!(!view.awaiting_save_receipt());
    view.cloud_speech.status = Status::Saving(Some(compatible(
        "https://test.example/v1/audio/transcriptions",
        Authentication::ApiKey,
    )));
    assert!(view.awaiting_save_receipt());
    view.cloud_speech.status = Status::Saving(None);
    assert!(view.awaiting_save_receipt());
}

#[test]
fn transcription_only_still_requires_audio_consent_for_the_same_meeting_mode() {
    let connection =
        CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "Model-ID".into());
    let mut panel = CloudSpeechPanel::new(Some(connection));
    let mut start = choices();
    start.transcription_only = true;
    let labels = ["Studio microphone".into(), "Test meeting".into()];
    assert!(panel
        .prepare_start(start.clone(), labels.clone(), Some("en".into()))
        .is_none());
    assert!(panel
        .confirm_start(&start.preparation, &start.context, false)
        .is_none());
    assert!(panel
        .prepare_start(start.clone(), labels, Some("en".into()))
        .is_none());
    assert!(
        matches!(panel.confirm_start(&start.preparation, &start.context, true),
        Some(PanelEvent::StartWithCloudSpeech { start, .. }) if start.transcription_only)
    );
}

#[test]
fn saved_cloud_connection_requires_a_fresh_confirmation_for_the_exact_sources() {
    let connection =
        CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "Model-ID".into());
    let mut panel = CloudSpeechPanel::new(Some(connection.clone()));
    let mut choices = choices();
    choices.context.notes = "Notes confirmed for this meeting.".into();
    let labels = ["Studio microphone".into(), "Test meeting".into()];
    assert!(panel
        .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
        .is_none());
    assert!(panel.awaiting_consent());
    let mut changed = choices.clone();
    changed.preparation.system_audio = MeetingSystemAudio::AllSystemAudio;
    assert!(panel
        .confirm_start(
            &changed.preparation,
            &changed.context,
            changed.transcription_only
        )
        .is_none());
    assert!(panel
        .confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only
        )
        .is_none());
    assert!(panel
        .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
        .is_none());
    changed = choices.clone();
    changed.context.notes = "New notes require fresh confirmation.".into();
    assert!(panel
        .confirm_start(
            &changed.preparation,
            &changed.context,
            changed.transcription_only
        )
        .is_none());
    assert!(panel
        .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
        .is_none());
    changed = choices.clone();
    changed.preparation.speech_language = Some("ru".into());
    assert!(panel
        .confirm_start(
            &changed.preparation,
            &changed.context,
            changed.transcription_only
        )
        .is_none());
    assert!(panel
        .prepare_start(choices.clone(), labels, Some("en".into()))
        .is_none());
    let confirmed = panel.confirm_start(
        &choices.preparation,
        &choices.context,
        choices.transcription_only,
    );
    assert!(
        matches!(confirmed, Some(PanelEvent::StartWithCloudSpeech { start, connection: confirmed })
        if start == choices && confirmed == connection)
    );
    assert!(panel
        .confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only
        )
        .is_none());
}

#[test]
fn cloud_start_uses_the_saved_fallback_without_replacing_the_local_draft() {
    let connection = CloudSpeechSettings::new(
        Provider::Deepgram,
        Region::EuropeanUnion,
        "fixture-model".into(),
    );
    let mut panel = CloudSpeechPanel::new(Some(connection.clone()));
    let mut draft = choices();
    draft.preparation.speech_language = Some("ru".into());
    assert!(panel
        .prepare_start(
            draft.clone(),
            ["Microphone".into(), "Video call".into()],
            Some("en".into()),
        )
        .is_none());
    let consent = panel.consent.as_ref().unwrap();
    assert_eq!(
        recognition_language(&consent.connection, &consent.fallback_language).as_deref(),
        Some("en")
    );
    let accepted = panel
        .confirm_start(&draft.preparation, &draft.context, draft.transcription_only)
        .unwrap();
    let PanelEvent::StartWithCloudSpeech {
        start,
        connection: accepted,
    } = accepted
    else {
        panic!("expected confirmed cloud start");
    };
    assert_eq!(accepted, connection);
    assert_eq!(start.preparation.speech_language.as_deref(), Some("en"));
    assert_eq!(draft.preparation.speech_language.as_deref(), Some("ru"));
}

#[test]
fn a_saved_key_can_be_reused_only_for_the_same_canonical_url_and_authentication() {
    let saved = compatible(
        "http://localhost:8080/Team/audio/transcriptions",
        Authentication::ApiKey,
    );
    let mut same = compatible(
        "http://127.0.0.1:8080/Team/audio/transcriptions",
        Authentication::ApiKey,
    );
    // The model may change on the same endpoint with a new authenticated check.
    same.model = "NewExactModel".into();
    assert!(can_reuse_credential(&saved, &same));
    assert!(!can_reuse_credential(
        &saved,
        &compatible(
            "http://127.0.0.1:8080/team/audio/transcriptions",
            Authentication::ApiKey,
        )
    ));
    assert!(!can_reuse_credential(
        &saved,
        &compatible(
            "http://127.0.0.1:8080/Team/audio/transcriptions",
            Authentication::NoAuth,
        )
    ));
}

#[test]
fn a_probe_confirmation_consumes_only_its_own_exact_route_once() {
    let settings = compatible(
        "https://server.example/stt/audio/transcriptions",
        Authentication::NoAuth,
    );
    let details = chunked_speech_details(&settings).unwrap();
    let mut panel = CloudSpeechPanel::new(None);
    panel.revision = 12;
    panel.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
        test: TestFile {
            settings: settings.clone(),
            details: details.clone(),
            verified_language: "en".into(),
        },
        credential: ProbeCredential::NoAuth,
    }));
    assert!(panel.take_chunked_probe(11).is_none());
    let confirmed = panel.take_chunked_probe(12).unwrap();
    assert_eq!(confirmed.test.settings, settings);
    assert_eq!(confirmed.test.details.recipient, details.recipient);
    assert!(matches!(confirmed.credential, ProbeCredential::NoAuth));
    assert!(panel.take_chunked_probe(12).is_none());
}

#[test]
fn changed_chunked_recipient_invalidates_pending_meeting_consent() {
    let settings = compatible(
        "https://server.example/stt/audio/transcriptions",
        Authentication::NoAuth,
    );
    let mut panel = CloudSpeechPanel::new(Some(settings.clone()));
    let choices = choices();
    assert!(panel
        .prepare_start(
            choices.clone(),
            ["Microphone".into(), "Video call".into()],
            Some("en".into())
        )
        .is_none());
    let mut changed = compatible(
        "https://new.example/stt/audio/transcriptions",
        Authentication::NoAuth,
    );
    changed.credential_id = settings.credential_id;
    panel.saved = Some(changed);
    assert!(panel
        .confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only
        )
        .is_none());
    assert!(!panel.awaiting_consent());
}

#[test]
fn a_regional_route_without_a_disclosable_project_cannot_be_approved() {
    let settings = CloudSpeechSettings::new_google(
        GoogleCloudSpeechRegion::Eu,
        "partial-".into(),
        "en-US".into(),
        "long".into(),
    );
    let mut panel = CloudSpeechPanel::new(Some(settings));
    let choices = choices();
    let labels = ["Microphone".into(), "Video call".into()];
    assert!(panel
        .prepare_start(choices.clone(), labels, Some("en".into()))
        .is_none());
    assert!(!panel.awaiting_consent());
    assert!(panel.invalid_saved_route() && panel.blocks_start());
    assert!(panel
        .confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only
        )
        .is_none());
}

#[test]
fn google_token_reuse_and_meeting_consent_are_bound_to_the_project_and_region() {
    let settings = CloudSpeechSettings::new_google(
        GoogleCloudSpeechRegion::Eu,
        "meeting-project".into(),
        "en-US".into(),
        "long".into(),
    );
    let mut same = settings.clone();
    same.model = "chirp_3".into();
    assert!(can_reuse_credential(&settings, &same));
    let mut other_region = settings.clone();
    other_region.region = Region::GoogleCloudSpeech(GoogleCloudSpeechRegion::Us);
    assert!(!can_reuse_credential(&settings, &other_region));
    let mut other_project = settings.clone();
    other_project.google_project = Some("other-project".into());
    assert!(!can_reuse_credential(&settings, &other_project));

    let mut panel = CloudSpeechPanel::new(Some(settings));
    let choices = choices();
    let sources = ["Microphone".into(), "Video call".into()];
    assert!(panel
        .prepare_start(choices.clone(), sources, Some("en".into()))
        .is_none());
    let disclosure = &panel.consent.as_ref().unwrap().disclosure;
    assert_eq!(disclosure.language.as_deref(), Some("en-US"));
    assert_eq!(disclosure.endpoint(), Some("https://eu-speech.googleapis.com/v2/projects/meeting-project/locations/eu/recognizers/_"));
    panel.saved = Some(other_project);
    assert!(panel
        .confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only
        )
        .is_none());
}

#[test]
fn local_start_has_no_cloud_consent_and_unknown_publication_blocks_start() {
    let mut panel = CloudSpeechPanel::new(None);
    let choices = choices();
    let labels = [String::new(), String::new()];
    assert!(
        matches!(panel.prepare_start(choices.clone(), labels.clone(), None), Some(PanelEvent::StartPrepared(start))
        if start == choices)
    );
    panel.status = Status::Reload;
    assert!(panel.prepare_start(choices, labels, None).is_none());
    assert!(!panel.awaiting_consent());
}

#[test]
fn retained_confirmation_cannot_authorize_a_later_meeting() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.session_running = false;
    let first = choices();
    let prep = view.preparation.as_mut().unwrap();
    prep.choices = first.preparation.clone();
    prep.submitting = true;
    view.cloud_speech.saved = Some(compatible(
        "https://server.example/stt/audio/transcriptions",
        Authentication::NoAuth,
    ));
    let labels = ["Mic".to_owned(), "Meeting".to_owned()];
    assert!(view
        .cloud_speech
        .prepare_start(first.clone(), labels.clone(), Some("en".into()))
        .is_none());
    let retained = ConsentDecision::Allow(first.request_id);
    let stale_cancel = ConsentDecision::Cancel(first.request_id);
    view.cloud_speech.cancel_start();
    let mut replacement = first;
    replacement.request_id = [2; 16];
    assert!(view
        .cloud_speech
        .prepare_start(replacement, labels, Some("en".into()))
        .is_none());
    assert!(view.finish_consent(retained).is_none());
    assert!(view.finish_consent(stale_cancel).is_none());
    assert!(view.cloud_speech.awaiting_consent());
}

#[test]
fn duplicate_consent_actions_cannot_reopen_an_in_flight_start() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.session_running = false;
    let start = choices();
    let prep = view.preparation.as_mut().unwrap();
    prep.choices = start.preparation.clone();
    prep.submitting = true;
    view.cloud_speech.saved = Some(compatible(
        "https://server.example/stt/audio/transcriptions",
        Authentication::NoAuth,
    ));
    assert!(view
        .cloud_speech
        .prepare_start(start, ["Mic".into(), "Meeting".into()], Some("en".into()))
        .is_none());
    assert!(matches!(
        view.finish_consent(ConsentDecision::Allow([1; 16])),
        Some(PanelEvent::StartWithCloudSpeech { .. })
    ));
    assert!(view
        .finish_consent(ConsentDecision::Allow([1; 16]))
        .is_none());
    assert!(view
        .finish_consent(ConsentDecision::Cancel([1; 16]))
        .is_none());
    assert!(view.preparation.as_ref().unwrap().submitting);
}

#[test]
fn local_speech_opens_on_the_list_and_a_cloud_route_opens_on_its_fields() {
    let mut local = CloudSpeechPanel::new(None);
    local.open_selection();
    assert!(local.choosing(), "local speech has no fields to show");
    let mut cloud = CloudSpeechPanel::new(Some(compatible(
        "http://localhost:8080/v1/audio/transcriptions",
        Authentication::NoAuth,
    )));
    cloud.open_selection();
    assert!(!cloud.choosing());
    cloud.picking = true;
    assert!(cloud.choosing());
    cloud.open_selection();
    assert!(
        !cloud.choosing(),
        "reopening starts on the saved route again"
    );
}

#[test]
fn a_result_that_was_read_does_not_greet_the_next_visit() {
    let route = compatible(
        "http://localhost:8080/v1/audio/transcriptions",
        Authentication::NoAuth,
    );
    let mut panel = CloudSpeechPanel::new(Some(route.clone()));
    for status in [Status::Saved, Status::Error(Failure::Key)] {
        panel.open_selection();
        panel.status = status;
        panel.forget_result();
        assert!(matches!(panel.status, Status::Idle));
    }
    // The host finished the save after the editor had closed.
    panel.open = false;
    panel.status = Status::Saved;
    panel.open_selection();
    assert!(
        !panel.settled(),
        "the editor would close as soon as it opens"
    );
    // What still holds is said again.
    panel.status = Status::Reload;
    panel.forget_result();
    assert!(panel.needs_reload());
    panel.rejected_saved = Some(route.credential_id);
    panel.status = Status::Error(Failure::Connection(CloudSpeechError::Authentication));
    panel.forget_result();
    assert!(matches!(
        panel.status,
        Status::Error(Failure::SavedAuthentication)
    ));
}

#[test]
fn switching_to_local_speech_needs_an_answered_question() {
    let mut local = CloudSpeechPanel::new(None);
    local.ask_to_use_local();
    assert!(!local.confirms_use_local(), "nothing is saved to replace");
    let mut cloud = CloudSpeechPanel::new(Some(compatible(
        "http://localhost:8080/v1/audio/transcriptions",
        Authentication::NoAuth,
    )));
    assert!(!cloud.confirms_use_local(), "nothing was asked");
    cloud.ask_to_use_local();
    assert!(cloud.confirms_use_local());
    assert!(!cloud.confirms_use_local(), "one question, one switch");
}

#[test]
fn a_region_code_is_named_by_its_country() {
    use freely_mac_host::protocol::MeetingLanguage::{English, Russian};
    for provider in Provider::catalog() {
        for region in provider.regions().iter().copied() {
            let coded = matches!(
                region,
                Region::AwsTranscribe(_) | Region::AzureSpeech(_) | Region::YandexSpeechKit(_)
            );
            assert_eq!(
                places::place(region, English).is_some(),
                places::place(region, Russian).is_some()
            );
            assert!(!coded || places::place(region, English).is_some());
        }
    }
}

#[test]
fn back_undoes_one_step_and_leaves_at_the_first() {
    let mut new = CloudSpeechPanel::new(None);
    new.open_selection();
    assert_eq!(new.step(), Step::Service);
    assert!(!new.step_back());
    // The key belongs to a region, so the region is asked before it.
    new.picking = false;
    new.provider = Some(Provider::AwsTranscribe);
    new.region = Region::Global;
    assert_eq!(new.step(), Step::Region);
    new.region = Provider::AwsTranscribe.regions()[0];
    assert_eq!(new.step(), Step::Details);
    assert!(new.step_back());
    assert_eq!(new.step(), Step::Service);
    let mut saved = CloudSpeechPanel::new(Some(compatible(
        "http://localhost:8080/v1/audio/transcriptions",
        Authentication::NoAuth,
    )));
    saved.open_selection();
    assert_eq!(saved.step(), Step::Details);
    assert!(!saved.step_back());
    saved.picking = true;
    assert!(saved.step_back(), "the list leads back to what is saved");
    assert_eq!(saved.step(), Step::Details);
    saved.status = Status::Reload;
    saved.picking = true;
    assert!(!saved.step_back(), "nothing changes before the reload");
}

#[test]
fn an_unused_speech_key_can_be_removed_and_is_remembered_until_then() {
    let key = compatible(
        "http://localhost:8080/v1/audio/transcriptions",
        Authentication::ApiKey,
    );
    let mut panel = CloudSpeechPanel::new(None);
    panel.status = Status::unused_key(key.clone());
    let revision = panel.revision;
    panel.remove_unused_key(revision.wrapping_add(1), |_| panic!("an old button"));
    panel.remove_unused_key(revision, |_| false);
    panel.forget_result();
    assert!(matches!(
        panel.status,
        Status::UnusedKey { again: true, .. }
    ));
    panel.remove_unused_key(revision, |asked| *asked == key);
    assert!(matches!(panel.status, Status::KeyRemoved));
    panel.remove_unused_key(revision, |_| panic!("it is gone"));
    panel.forget_result();
    assert!(matches!(panel.status, Status::Idle));
}
