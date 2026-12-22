use super::*;
use freely_mac_host::protocol::{CloudSpeechSettingsRequest, MeetingContextSettings};
use freely_storage::{
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, DesktopSettings,
    MeetingContextPreset, PreferencesError, SystemAudioScope,
};

#[test]
fn saving_next_whisper_language_compares_the_exact_engine_and_raw_locale() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.local_speech = DesktopLocalSpeechModel::Whisper {
        model_id: "whisper-base-q5_1".into(),
    };
    settings.preferences.audio.speech_language = "en-US".into();
    settings.preferences.audio.microphone_enabled = true;
    store.open_writer().unwrap().save(&settings).unwrap();

    for (model, locale) in [("whisper-small", "en-US"), ("whisper-base-q5_1", "en")] {
        assert_eq!(
            save_whisper_language(&store, model, locale, WhisperLanguage::Russian),
            Err(LanguageSaveError::ReloadRequired)
        );
        assert_eq!(store.read_existing().unwrap(), settings);
    }
    assert_eq!(
        save_whisper_language(
            &store,
            "whisper-base-q5_1",
            "en-US",
            WhisperLanguage::Russian
        ),
        Ok(WhisperLanguage::Russian)
    );
    settings.preferences.audio.speech_language = "ru".into();
    assert_eq!(store.read_existing().unwrap(), settings);
    let next = meeting_preparation(&store.read_existing().unwrap());
    assert_eq!(next.speech_language.as_deref(), Some("ru"));
    save_meeting_preparation(&store, next, None, false, None).unwrap();
    assert_eq!(
        store
            .read_existing()
            .unwrap()
            .preferences
            .audio
            .speech_language,
        "ru"
    );

    settings.cloud_speech = Some(CloudSpeechSettings::new_yandex(
        freely_storage::YandexSpeechKitRegion::Kazakhstan,
        "ru-RU".into(),
        "general:rc".into(),
    ));
    store.open_writer().unwrap().save(&settings).unwrap();
    assert_eq!(
        save_whisper_language(&store, "whisper-base-q5_1", "ru", WhisperLanguage::Auto),
        Err(LanguageSaveError::ReloadRequired)
    );
    assert_eq!(store.read_existing().unwrap(), settings);
}

#[test]
fn saving_answer_language_preserves_other_languages_and_the_answer_connection() {
    let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.api_answer = Some(connection);
    settings.interface_language = InterfaceLanguage::Russian;
    settings.preferences.audio.speech_language = "auto".into();
    settings.preferences.ai.answer_language = "German".into();
    store.open_writer().unwrap().save(&settings).unwrap();

    assert_eq!(
        save_answer_language(&store, "English", MeetingLanguage::Russian),
        Err(LanguageSaveError::ReloadRequired)
    );
    assert_eq!(store.read_existing().unwrap(), settings);
    assert_eq!(
        save_answer_language(&store, "German", MeetingLanguage::English),
        Ok(MeetingLanguage::English)
    );
    settings.preferences.ai.answer_language = "English".into();
    assert_eq!(store.read_existing().unwrap(), settings);
    assert_eq!(
        save_answer_language(&store, "English", MeetingLanguage::Russian),
        Ok(MeetingLanguage::Russian)
    );
    settings.preferences.ai.answer_language = "Russian".into();
    assert_eq!(store.read_existing().unwrap(), settings);

    let mut preparation = meeting_preparation(&settings);
    preparation.interface_language = MeetingLanguage::English;
    preparation.speech_language = Some("ru".into());
    let reviewed = AnswerRouteSelection::from_settings(&settings);
    save_meeting_preparation(&store, preparation, None, false, Some(&reviewed)).unwrap();
    let started = store.read_existing().unwrap();
    assert_eq!(started.interface_language, InterfaceLanguage::English);
    assert_eq!(started.preferences.audio.speech_language, "ru");
    assert_eq!(started.preferences.ai.answer_language, "Russian");
    assert_eq!(started.api_answer.as_ref().unwrap().model, "fixture");
}

#[test]
fn meeting_start_rejects_unreviewed_replacement_credentials_before_saving() {
    let (_directory, store) = fixture_store();
    let mut current = store.read_existing().unwrap();
    current.preferences.audio.microphone_enabled = true;
    current.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::OpenAi,
        "same-model".into(),
    ));
    let reviewed = AnswerRouteSelection::from_settings(&current);
    // Same provider and model, but a different credential was committed by
    // another settings owner while the user was reviewing the meeting.
    current.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::OpenAi,
        "same-model".into(),
    ));
    store.open_writer().unwrap().save(&current).unwrap();
    let choices = meeting_preparation(&current);
    for old in [Some(&reviewed), None] {
        assert_eq!(
            save_meeting_preparation(&store, choices.clone(), None, false, old),
            Err(PreferencesError::AnswerSelectionChanged)
        );
        assert_eq!(store.read_existing().unwrap(), current);
    }
    let transcript = save_meeting_preparation(&store, choices, None, true, None).unwrap();
    assert!(transcript.plan.is_none());
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        current.api_answer
    );
}

#[test]
fn meeting_context_saves_only_against_current_presets_and_preserves_other_settings() {
    let (_directory, store) = fixture_store();
    let mut unrelated = store.read_existing().unwrap();
    let expected = MeetingContextSettings::from_preferences(&unrelated.preferences);
    unrelated.interface_language = InterfaceLanguage::Russian;
    store.open_writer().unwrap().save(&unrelated).unwrap();

    let preset = MeetingContextPreset::WorkMeeting;
    let mut proposed = expected.clone();
    proposed.selected = Some(preset);
    proposed.replace_instructions(
        preset,
        "Prioritize decisions.\nRecord unresolved items.".into(),
    );
    let saved = meeting_context::save(
        &store,
        MeetingContextSave {
            expected: expected.clone(),
            proposed: proposed.clone(),
        },
    )
    .unwrap();
    assert_eq!(saved, proposed);
    let stored = store.read_existing().unwrap();
    assert_eq!(stored.interface_language, InterfaceLanguage::Russian);
    assert_eq!(
        stored
            .preferences
            .selected_profile()
            .unwrap()
            .custom_instructions,
        proposed.instructions(preset)
    );

    let mut stale_proposal = expected.clone();
    stale_proposal.selected = Some(MeetingContextPreset::Interview);
    assert_eq!(
        meeting_context::save(
            &store,
            MeetingContextSave {
                expected,
                proposed: stale_proposal,
            },
        ),
        Err(MeetingContextSaveFailure::SelectionChanged)
    );
    assert_eq!(store.read_existing().unwrap(), stored);
}

#[test]
fn plan_scope_pins_the_bytes_committed_by_meeting_start() {
    use freely_storage::{
        ChatGptPendingRegistration, ChatGptPlanAnswerSettings, ChatGptPlanMetadata,
    };
    let (_directory, store) = fixture_store();
    let mut settings = DesktopSettings::default();
    let mut accounts =
        ChatGptPlanMetadata::new("0e563bef-2c84-4c76-aa5f-9fe11eadfce2".parse().unwrap()).unwrap();
    let pending = ChatGptPendingRegistration {
        account_id: "b4b3a6c7-56e9-4183-aa31-89986826c2d2".parse().unwrap(),
        issued_client_id: "oaiapp_Fixture.V1".into(),
    };
    accounts.set_pending_registration(pending.clone()).unwrap();
    accounts
        .finish_pending_registration(&pending, "Fixture:Account".into())
        .unwrap();
    settings.chatgpt = Some(accounts);
    settings.chatgpt_answer = Some(ChatGptPlanAnswerSettings {
        account_id: pending.account_id,
        model_slug: "Plan:Exact/V1".into(),
    });
    store.open_writer().unwrap().save(&settings).unwrap();
    let (_, previous) = store.read_with_revision().unwrap();

    let choices = MeetingPreparation {
        onboarding_completed: true,
        interface_language: MeetingLanguage::Russian,
        speech_language: Some("ru".into()),
        microphone: MeetingMicrophone::SystemDefault,
        system_audio: MeetingSystemAudio::Off,
    };
    let transcript = save_meeting_preparation(&store, choices.clone(), None, true, None).unwrap();
    assert!(transcript.plan.is_none());
    assert_eq!(
        store.read_existing().unwrap().chatgpt_answer,
        settings.chatgpt_answer
    );
    let reviewed = AnswerRouteSelection::from_settings(&settings);
    let committed =
        save_meeting_preparation(&store, choices, None, false, Some(&reviewed)).unwrap();
    let (current, revision) = store.read_with_revision().unwrap();
    let scope = committed.plan.unwrap();
    assert_eq!(scope.revision, committed.settings_revision);
    assert_ne!(previous, revision);
    assert!(scope.matches_settings(&current, revision));
    assert!(!scope.matches_settings(&current, previous));
    assert_eq!(current.interface_language, InterfaceLanguage::Russian);
}

#[test]
fn a_late_cloud_speech_probe_cannot_replace_a_newer_key() {
    let (_directory, store) = fixture_store();
    let deepgram = || {
        CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        )
    };
    let mut current = store.read_existing().unwrap();
    let pending = CloudSpeechSettingsRequest {
        expected: current.cloud_speech.clone(),
        proposed: Some(deepgram()),
        verified_language: Some(current.preferences.audio.speech_language.clone()),
    };
    current.cloud_speech = Some(deepgram());
    store.open_writer().unwrap().save(&current).unwrap();
    assert_eq!(
        save_cloud_speech(&store, pending),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    let disconnect = CloudSpeechSettingsRequest {
        expected: current.cloud_speech.replace(deepgram()),
        proposed: None,
        verified_language: None,
    };
    store.open_writer().unwrap().save(&current).unwrap();
    assert_eq!(
        save_cloud_speech(&store, disconnect),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    assert_eq!(store.read_existing().unwrap(), current);
}

#[test]
fn speech_verification_binds_only_the_language_used_by_the_probe() {
    let (_directory, store) = fixture_store();
    let mut current = store.read_existing().unwrap();
    let mut request = CloudSpeechSettingsRequest {
        expected: None,
        proposed: Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::Global,
            "nova-3".into(),
        )),
        verified_language: Some("en".into()),
    };
    current.preferences.audio.speech_language = "ru".into();
    current.interface_language = InterfaceLanguage::Russian;
    store.open_writer().unwrap().save(&current).unwrap();
    assert_eq!(
        save_cloud_speech(&store, request.clone()),
        Err(ApiAnswerSettingsFailure::SelectionChanged)
    );
    request.proposed = Some(CloudSpeechSettings::new_azure_fast(
        freely_storage::AzureSpeechRegion::EastUs,
        "en-US".into(),
    ));
    request.verified_language = Some("en-US".into());
    current.cloud_speech = request.proposed.clone();
    let updated = save_cloud_speech(&store, request).unwrap();
    assert_eq!(updated.saved, current.cloud_speech);
    assert_eq!(store.read_existing().unwrap(), current);
}

#[test]
fn a_mac_meeting_requires_fresh_consent_for_the_saved_speech_connection() {
    let (_directory, store) = fixture_store();
    let cloud = CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::EuropeanUnion,
        "exact-model".into(),
    );
    let stale = CloudSpeechSettings::new(cloud.provider, cloud.region, cloud.model.clone());
    save_cloud_speech(
        &store,
        CloudSpeechSettingsRequest {
            expected: None,
            proposed: Some(cloud.clone()),
            verified_language: Some("en".into()),
        },
    )
    .unwrap();
    let prepare = MeetingPreparation {
        onboarding_completed: true,
        interface_language: MeetingLanguage::English,
        speech_language: Some("ru".into()),
        microphone: MeetingMicrophone::Off,
        system_audio: MeetingSystemAudio::Application {
            bundle_id: "org.example.Meeting".into(),
        },
    };
    for unconfirmed in [None, Some(stale)] {
        assert_eq!(
            save_meeting_preparation(&store, prepare.clone(), unconfirmed, true, None),
            Err(PreferencesError::CloudSpeechConsentRequired)
        );
    }
    assert_eq!(
        save_meeting_preparation(&store, prepare.clone(), Some(cloud.clone()), false, None),
        Err(PreferencesError::CloudSpeechConsentRequired)
    );
    let mut approved = prepare.clone();
    approved.speech_language = Some("en".into());
    let committed =
        save_meeting_preparation(&store, approved, Some(cloud.clone()), true, None).unwrap();
    assert_eq!(
        store.read_with_revision().unwrap().1,
        Some(committed.settings_revision)
    );
    let grant = committed.speech.unwrap();
    assert_eq!(grant.connection, cloud);
    assert_eq!(grant.audio.speech_language, "en");
    assert!(!grant.audio.microphone_enabled);
    assert!(grant.audio.system_audio_enabled);
    assert_eq!(grant.audio.system_scope, SystemAudioScope::Application);
    assert_eq!(
        grant.audio.application_bundle_id.as_deref(),
        Some("org.example.Meeting")
    );
    save_cloud_speech(
        &store,
        CloudSpeechSettingsRequest {
            expected: Some(cloud),
            proposed: None,
            verified_language: None,
        },
    )
    .unwrap();
    assert_eq!(
        save_meeting_preparation(&store, prepare, None, false, None)
            .unwrap()
            .speech,
        None
    );
    assert_eq!(
        store
            .read_existing()
            .unwrap()
            .preferences
            .audio
            .speech_language,
        "ru"
    );
}

#[test]
fn a_saved_all_system_audio_choice_is_turned_off_and_reported_at_launch() {
    let mut settings = DesktopSettings::default();
    let audio = &mut settings.preferences.audio;
    audio.system_audio_enabled = true;
    audio.system_scope = SystemAudioScope::AllSystemAudio;
    // Each meeting chooses All system audio again, so it is never handed
    // back as the next meeting's source, and the panel is told why.
    assert_eq!(
        meeting_preparation(&settings).system_audio,
        MeetingSystemAudio::Off
    );
    assert!(system_audio_reset(&settings));
    settings.preferences.audio.system_audio_enabled = false;
    assert!(!system_audio_reset(&settings));
    let audio = &mut settings.preferences.audio;
    audio.system_audio_enabled = true;
    audio.system_scope = SystemAudioScope::Application;
    audio.application_bundle_id = Some("org.example.Meeting".into());
    assert!(!system_audio_reset(&settings));
    assert_eq!(
        meeting_preparation(&settings).system_audio,
        MeetingSystemAudio::Application {
            bundle_id: "org.example.Meeting".into()
        }
    );
}
