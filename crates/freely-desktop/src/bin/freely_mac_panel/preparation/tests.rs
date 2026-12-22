use super::*;
use crate::preparation::controls::PrimaryAction;
use crate::settings_window::AnswerSettingsEditor;
use crate::view::welcome::Action;
use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};

fn first_run() -> PanelView {
    // No device enumeration, model installation, vault or provider access.
    let mut view = crate::view::tests::active_panel(Default::default());
    view.session_running = false;
    let prep = view.preparation.as_mut().unwrap();
    prep.choices.onboarding_completed = false;
    prep.page = SetupPage::initial(false);
    view
}

fn navigate(view: &mut PanelView, action: Action, expected: SetupPage) {
    assert!(view.activate_welcome(action).is_none());
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(prep.page, expected);
    if expected.step().is_some() {
        // Construct the production GPUI tree without a WindowServer. This
        // catches duplicate hover, focus and other first-paint assertions.
        drop(render_guide(prep, view, None, None));
    }
}

#[test]
fn guide_builds_all_steps_without_a_window_in_both_languages_and_text_sizes() {
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        for percent in [100, 200] {
            let mut view = first_run();
            view.text_size.saved = percent;
            view.preparation
                .as_mut()
                .unwrap()
                .choices
                .interface_language = language;
            navigate(
                &mut view,
                Action::Back(SetupPage::Welcome),
                SetupPage::Welcome,
            );
            navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
            view.preparation
                .as_mut()
                .unwrap()
                .inventory
                .default_microphone = true;
            navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
            navigate(&mut view, Action::ChooseModel, SetupPage::Models);
            view.preparation.as_mut().unwrap().model =
                Some(ModelPreparation::new(None, ModelState::Missing));
            navigate(
                &mut view,
                Action::Back(SetupPage::Models),
                SetupPage::Speech,
            );
            let progress = freely_stt::ModelInstallProgress {
                phase: "Downloading model".into(),
                completed_bytes: 42,
                total_bytes: 100,
            };
            view.preparation
                .as_mut()
                .unwrap()
                .model
                .as_mut()
                .unwrap()
                .set_state(ModelState::Progress(progress));
            navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
            navigate(
                &mut view,
                Action::Back(SetupPage::Answers),
                SetupPage::Speech,
            );
            view.preparation
                .as_mut()
                .unwrap()
                .model
                .as_mut()
                .unwrap()
                .set_state(ModelState::Ready);
            navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
            navigate(&mut view, Action::ConnectAi, SetupPage::AnswerConnections);
            select_local_provider(&mut view);
            navigate(
                &mut view,
                Action::Back(SetupPage::AnswerConnections),
                SetupPage::Answers,
            );
            navigate(&mut view, Action::UseAi, SetupPage::Ready);
            assert!(view.can_request_start());
        }
    }
}

fn choose_in_panel(view: &mut PanelView, value: Choice) {
    let revision = view.preparation.as_ref().unwrap().choice_revision;
    view.apply_setup_choice(SetupChoice {
        origin: ModelControlOrigin::Preparation,
        revision,
        value,
    });
}

pub(crate) fn guide_with_local_speech() -> PanelView {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    view.preparation.as_mut().unwrap().model = Some(ModelPreparation::new(None, ModelState::Ready));
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    view
}

/// Called by the credential failure tests with the genuine rejected editor.
pub(crate) fn check_rejected_route(mut view: PanelView) {
    assert!(view.answer_access_denied());
    assert!(view.selected_answer_details().is_none());
    navigate(&mut view, Action::UseAi, SetupPage::Answers);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    assert!(view.can_request_start());
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    prep.set_transcription_only(false);
    assert!(!view.can_request_start());
    choose_in_panel(&mut view, Choice::TranscriptionOnly(true));
    assert!(view.can_request_start());
    // A delayed "Use saved AI" click cannot re-enable the rejected route.
    choose_in_panel(&mut view, Choice::TranscriptionOnly(false));
    let Some(PanelEvent::StartPrepared(start)) = view.start_prepared() else {
        panic!("local transcription should remain available after a rejection")
    };
    assert!(start.transcription_only);
    assert!(start.reviewed_answer.is_none());
}

pub(crate) fn select_local_provider(view: &mut PanelView) {
    let profile = LocalAnswerProfile::Ollama;
    view.local_answers.as_mut().unwrap().saved = Some(LocalAnswerSettings {
        profile,
        endpoint: profile.default_endpoint().into(),
        model: "fixture-model".into(),
    });
}

#[test]
fn guide_requires_audio_then_verified_speech_and_expires_previous_controls() {
    let mut view = first_run();
    assert!(matches!(
        view.activate_welcome(Action::SetLanguage(MeetingLanguage::Russian)),
        Some(Message::IdleMenuLanguageChanged(MeetingLanguage::Russian))
    ));
    navigate(&mut view, Action::ConnectAi, SetupPage::Welcome);
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Audio);
    choose_in_panel(&mut view, Choice::Microphone(MeetingMicrophone::Off));
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Audio);
    choose_in_panel(
        &mut view,
        Choice::SystemAudio(MeetingSystemAudio::AllSystemAudio),
    );
    let prep = view.preparation.as_ref().unwrap();
    assert!(guide::audio_guidance(prep).contains("уведомления"));
    let stale = SetupChoice {
        origin: ModelControlOrigin::Preparation,
        revision: prep.choice_revision,
        value: Choice::SystemAudio(MeetingSystemAudio::Off),
    };
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::Back(SetupPage::Audio), SetupPage::Speech);
    navigate(&mut view, Action::Back(SetupPage::Speech), SetupPage::Audio);
    view.apply_setup_choice(stale);
    assert_eq!(
        view.preparation.as_ref().unwrap().choices.system_audio,
        MeetingSystemAudio::AllSystemAudio
    );
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Speech);
    view.preparation.as_mut().unwrap().model =
        Some(ModelPreparation::new(None, ModelState::Missing));
    let original_download = view.model_control(ModelControlOrigin::Preparation).unwrap();
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Speech);
    navigate(&mut view, Action::ChooseModel, SetupPage::Models);
    assert!(view
        .model_control(ModelControlOrigin::Preparation)
        .is_none());
    navigate(
        &mut view,
        Action::Back(SetupPage::Models),
        SetupPage::Speech,
    );
    assert_ne!(
        view.model_control(ModelControlOrigin::Preparation),
        Some(original_download)
    );
    for state in [
        ModelState::Checking,
        ModelState::Cancelling,
        ModelState::Cancelled,
        ModelState::Failed(freely_stt::ModelInstallError::DownloadFailed),
    ] {
        view.preparation
            .as_mut()
            .unwrap()
            .model
            .as_mut()
            .unwrap()
            .set_state(state);
        navigate(&mut view, Action::ConfirmSpeech, SetupPage::Speech);
        assert!(view.start_prepared().is_none());
    }
    view.preparation
        .as_mut()
        .unwrap()
        .model
        .as_mut()
        .unwrap()
        .set_state(ModelState::Ready);
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    assert_eq!(view.settings_language(), MeetingLanguage::Russian);
    assert!(view.start_prepared().is_none());
}

#[test]
fn a_running_download_lets_the_guide_go_on_and_only_start_waits() {
    let mut view = guide_with_local_speech();
    navigate(
        &mut view,
        Action::Back(SetupPage::Answers),
        SetupPage::Speech,
    );
    let set_model = |view: &mut PanelView, state| {
        let prep = view.preparation.as_mut().unwrap();
        prep.model.as_mut().unwrap().set_state(state);
    };
    set_model(&mut view, ModelState::Downloading);
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Welcome(Action::ConfirmSpeech))
    ));
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    assert!(view.setup_primary_action().is_none());
    assert!(view.start_prepared().is_none());
    // A download that fails meanwhile is told on Review, with Retry there.
    set_model(
        &mut view,
        ModelState::Failed(freely_stt::ModelInstallError::DownloadFailed),
    );
    let prep = view.preparation.as_ref().unwrap();
    let row = setup::Summary::new(prep, &view).speech;
    assert!(matches!(
        row.shown.state,
        page::RowState::Trouble(Tone::Danger, _)
    ));
    assert_eq!(
        view.model_control(ModelControlOrigin::Preparation)
            .map(|control| control.action),
        Some(crate::model::ModelAction::Repair)
    );
    set_model(&mut view, ModelState::Ready);
    assert!(view.can_request_start());
    // A choice still being saved is not on its way yet.
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Speech);
    prep.lose_speech_save();
    set_model(&mut view, ModelState::Downloading);
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Speech);
}

#[test]
fn the_one_open_call_app_is_chosen_once_and_a_browser_never_is() {
    let app = |bundle_id: &str| AudioApplication {
        pid: 1,
        bundle_id: bundle_id.into(),
        name: String::new(),
    };
    let zoom = || MeetingSystemAudio::Application {
        bundle_id: "us.zoom.xos".into(),
    };
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    let prep = view.preparation.as_mut().unwrap();
    prep.inventory.default_microphone = true;
    prep.inventory.applications = vec![app("com.apple.Safari")];
    prep.suggest_call_app();
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
    assert!(prep.hears_only_you());
    // Review offers the way to the apps. The audio page itself has them.
    let offer = |prep: &Preparation| setup::audio_offer(prep, MeetingLanguage::English);
    assert!(offer(prep).is_none());
    prep.page = SetupPage::Ready;
    assert!(offer(prep).is_some_and(|(_, _, choice)| choice == Choice::ChooseCallApp));
    prep.page = SetupPage::Audio;
    // Freely cannot know which of two apps the call is in.
    prep.inventory.applications = vec![app("us.zoom.xos"), app("com.tinyspeck.slackmacgap")];
    prep.suggest_call_app();
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
    prep.inventory.applications = vec![app("com.apple.Safari"), app("us.zoom.xos")];
    prep.suggest_call_app();
    assert_eq!(prep.choices.system_audio, zoom());
    assert!(!prep.hears_only_you());
    assert!(guide::audio_guidance(prep).contains("your microphone and"));
    // Off is an answer, and coming back to the page keeps it.
    choose_in_panel(&mut view, Choice::SystemAudio(MeetingSystemAudio::Off));
    let prep = view.preparation.as_mut().unwrap();
    prep.suggest_call_app();
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
}

#[test]
fn guide_transcription_only_never_uses_a_saved_answer_connection() {
    let mut view = guide_with_local_speech();
    select_local_provider(&mut view);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let Some(PanelEvent::StartPrepared(start)) = view.start_prepared() else {
        panic!("review should submit one local start")
    };
    assert!(start.transcription_only);
    assert!(start.reviewed_answer.is_none());
    assert_eq!(start.context, Default::default());
    assert!(view.has_answer_connection());
    assert!(view.start_prepared().is_none());
    navigate(&mut view, Action::Back(SetupPage::Ready), SetupPage::Ready);
    let prep = view.preparation.as_mut().unwrap();
    prep.session_started();
    assert!(!prep.choices.onboarding_completed);
    prep.capture_ready([0; 16]);
    assert_eq!(prep.page, SetupPage::Ready);
    prep.capture_ready(start.request_id);
    assert!(prep.choices.onboarding_completed);
    assert_eq!(prep.page, SetupPage::Preparation);
    assert!(!prep.transcription_only);
}

#[test]
fn guide_only_uses_saved_ai_after_an_explicit_choice() {
    let mut view = guide_with_local_speech();
    let open = Action::Provider(AnswerSettingsEditor::Local);
    navigate(&mut view, open, SetupPage::Answers);
    navigate(&mut view, Action::ConnectAi, SetupPage::AnswerConnections);
    assert!(matches!(
        view.activate_welcome(open),
        Some(Message::LocalAnswer(
            crate::view::local_answers::Action::Open
        ))
    ));
    // Closing or cancelling the editor returns to the picker.
    navigate(&mut view, Action::UseAi, SetupPage::AnswerConnections);
    assert!(view.setup_primary_action().is_none());
    select_local_provider(&mut view);
    assert!(view
        .selected_answer_details()
        .unwrap()
        .contains("fixture-model"));
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Welcome(Action::UseAi))
    ));
    view.local_answers.as_mut().unwrap().open = true;
    navigate(&mut view, Action::UseAi, SetupPage::AnswerConnections);
    assert!(view.setup_primary_action().is_none());
    view.local_answers.as_mut().unwrap().open = false;
    navigate(&mut view, Action::UseAi, SetupPage::Ready);
    view.local_answers.as_mut().unwrap().saved = None;
    assert!(view.start_prepared().is_none());
    navigate(
        &mut view,
        Action::Back(SetupPage::Ready),
        SetupPage::Answers,
    );
    select_local_provider(&mut view);
    navigate(&mut view, Action::UseAi, SetupPage::Ready);
    let Some(PanelEvent::StartPrepared(start)) = view.start_prepared() else {
        panic!("expected prepared meeting")
    };
    assert!(!start.transcription_only);
    assert_eq!(
        start.reviewed_answer.as_deref(),
        Some(&view.answer_route_selection())
    );
}

#[test]
fn guide_requires_another_review_if_hide_and_show_replaced_the_recipient() {
    let mut view = guide_with_local_speech();
    select_local_provider(&mut view);
    navigate(&mut view, Action::UseAi, SetupPage::Ready);
    assert!(view.can_request_start());
    view.local_answers
        .as_mut()
        .unwrap()
        .saved
        .as_mut()
        .unwrap()
        .model = "other-model".into();
    assert!(!view.can_request_start());
    assert!(view.start_prepared().is_none());
    navigate(
        &mut view,
        Action::Back(SetupPage::Ready),
        SetupPage::Answers,
    );
    navigate(&mut view, Action::UseAi, SetupPage::Ready);
    assert!(view.can_request_start());
}

#[test]
fn guide_does_not_offer_an_unavailable_default_microphone_or_auto_enable_system_audio() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    let prep = view.preparation.as_mut().unwrap();
    prep.check_initial_microphone();
    assert_eq!(prep.choices.microphone, MeetingMicrophone::Off);
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
    assert!(prep.inventory.no_microphone());
    assert_eq!(
        setup::audio_reason(prep),
        "Choose a microphone or meeting audio"
    );
    prep.inventory.default_microphone = true;
    assert!(!prep.selected_audio_available());
    choose_in_panel(
        &mut view,
        Choice::Microphone(MeetingMicrophone::SystemDefault),
    );
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
}

#[test]
fn guide_blocks_partial_capture_if_the_selected_meeting_app_disappears() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    let prep = view.preparation.as_mut().unwrap();
    prep.inventory.default_microphone = true;
    assert!(guide::audio_guidance(prep).contains("Only you"));
    prep.inventory.applications.push(AudioApplication {
        pid: 123,
        bundle_id: "test.app".into(),
        name: "Meeting".into(),
    });
    choose_in_panel(
        &mut view,
        Choice::SystemAudio(MeetingSystemAudio::Application {
            bundle_id: "test.app".into(),
        }),
    );
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    view.preparation.as_mut().unwrap().model = Some(ModelPreparation::new(None, ModelState::Ready));
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    assert!(view.can_request_start());
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .applications
        .clear();
    assert!(view.start_prepared().is_none());
    navigate(&mut view, Action::ReviewAudio, SetupPage::Audio);
    // The page no longer says the app is heard, and its column says why.
    let prep = view.preparation.as_ref().unwrap();
    assert!(!guide::audio_guidance(prep).contains("will hear"));
    assert!(prep.meeting_app_missing());
    assert_eq!(speech::missing_app(prep), "test.app isn't open");
    choose_in_panel(&mut view, Choice::SystemAudio(MeetingSystemAudio::Off));
    // Fixing the step from Review returns there with the earlier decision.
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Ready);
    assert!(view.preparation.as_ref().unwrap().transcription_only);
    assert!(view.can_request_start());
}

#[test]
fn guide_keeps_cloud_connection_separate_from_per_meeting_consent() {
    let mut view = first_run();
    view.cloud_speech.saved = Some(freely_storage::CloudSpeechSettings::new_openai_compatible(
        freely_storage::CompatibleSpeechEndpoint::new(
            "https://test.example/v1/audio/transcriptions",
            freely_storage::CompatibleSpeechAuthentication::NoAuth,
        )
        .unwrap(),
        "test-model".into(),
    ));
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::ChooseModel, SetupPage::Speech);
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.as_mut().unwrap();
    let start = MeetingStart {
        request_id: [8; 16],
        preparation: prep.choices.clone(),
        transcription_only: prep.transcription_only,
        reviewed_answer: None,
        context: Default::default(),
    };
    assert!(view
        .cloud_speech
        .prepare_start(start, prep.source_labels(), Some("en".into()))
        .is_none());
    assert!(view.cloud_speech.awaiting_consent());
    assert!(!view.can_request_start());
    assert!(view
        .finish_consent(cloud_speech_ui::ConsentDecision::Cancel([8; 16]))
        .is_none());
    assert!(view.preparation.as_ref().unwrap().transcription_only);
    assert!(view.can_request_start());
}

#[test]
fn a_new_profile_detects_the_language_and_a_used_one_keeps_its_own() {
    let draft = |onboarding_completed, language: Option<&str>| {
        let mut choices = first_run().preparation.unwrap().choices;
        choices.onboarding_completed = onboarding_completed;
        choices.speech_language = language.map(str::to_owned);
        let page = SetupPage::initial(onboarding_completed);
        let prep = Preparation::new(choices, DesktopLocalSpeechModel::Parakeet, page, None);
        prep.choices.speech_language
    };
    assert_eq!(draft(false, Some("en")).as_deref(), Some("auto"));
    assert_eq!(draft(false, None).as_deref(), Some("auto"));
    assert_eq!(draft(false, Some("ru")).as_deref(), Some("ru"));
    assert_eq!(draft(true, Some("en")).as_deref(), Some("en"));
}

fn deepgram() -> freely_storage::CloudSpeechSettings {
    freely_storage::CloudSpeechSettings::new(
        freely_storage::CloudSpeechProvider::Deepgram,
        freely_storage::CloudSpeechRegion::Global,
        "nova-3".into(),
    )
}

#[test]
fn the_language_can_be_chosen_wherever_the_transcription_has_to_be_told() {
    use freely_storage::CloudSpeechProvider as Provider;
    let mut view = guide_with_local_speech();
    navigate(
        &mut view,
        Action::Back(SetupPage::Answers),
        SetupPage::Speech,
    );
    let asks = |view: &PanelView| {
        let prep = view.preparation.as_ref().unwrap();
        view.asks_speech_language(prep)
    };
    let choose = |view: &mut PanelView, language: WhisperLanguage| {
        choose_in_panel(view, Choice::SpeechLanguage(language));
        view.preparation
            .as_ref()
            .unwrap()
            .choices
            .speech_language
            .clone()
    };
    // Parakeet hears the language by itself.
    let before = choose(&mut view, WhisperLanguage::Russian);
    assert!(!asks(&view) && before.as_deref() != Some("ru"));
    view.cloud_speech.saved = Some(deepgram());
    assert!(asks(&view));
    let prep = view.preparation.as_ref().unwrap();
    drop(render_guide(prep, &view, None, None));
    assert_eq!(
        choose(&mut view, WhisperLanguage::Russian).as_deref(),
        Some("ru")
    );
    let prep = view.preparation.as_ref().unwrap();
    assert!(setup::Summary::new(prep, &view)
        .speech
        .shown
        .spoken()
        .ends_with("Deepgram · Russian"));
    // These keep a language of their own with the connection.
    for provider in [
        Provider::AwsTranscribe,
        Provider::GoogleCloudSpeech,
        Provider::YandexSpeechKit,
        Provider::AzureFast,
    ] {
        view.cloud_speech.saved.as_mut().unwrap().provider = provider;
        assert!(!asks(&view), "{provider:?}");
    }
}

#[test]
fn a_language_chosen_on_the_consent_page_asks_again_under_a_new_start() {
    use cloud_speech_ui::ConsentDecision;
    let mut view = guide_with_local_speech();
    view.cloud_speech.saved = Some(deepgram());
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let ask = |view: &mut PanelView, request| {
        let prep = view.preparation.as_mut().unwrap();
        let start = MeetingStart {
            request_id: request,
            preparation: prep.choices.clone(),
            transcription_only: true,
            reviewed_answer: None,
            context: Default::default(),
        };
        prep.submitting = true;
        prep.pending_start = Some(request);
        let labels = prep.source_labels();
        view.cloud_speech
            .prepare_start(start, labels, Some("en".into()));
        assert_eq!(view.cloud_speech.consent_id(), Some(request));
    };
    ask(&mut view, [7; 16]);
    // A press for another start changes nothing.
    view.change_consent_language([9; 16], WhisperLanguage::Russian);
    assert_eq!(view.cloud_speech.consent_id(), Some([7; 16]));
    let prep = view.preparation.as_mut().unwrap();
    prep.set_speech_language(WhisperLanguage::Russian);
    view.ask_consent_again(Some("ru".into()));
    let asked = view.cloud_speech.consent_id().unwrap();
    assert_ne!(asked, [7; 16]);
    assert_eq!(
        view.preparation.as_ref().unwrap().pending_start,
        Some(asked)
    );
    // A press that agreed to English does not start a Russian meeting.
    assert!(view
        .finish_consent(ConsentDecision::Allow([7; 16]))
        .is_none());
    let Some(PanelEvent::StartWithCloudSpeech { start, .. }) =
        view.finish_consent(ConsentDecision::Allow(asked))
    else {
        panic!("the question about the new language was answered")
    };
    assert_eq!(start.request_id, asked);
    assert_eq!(start.preparation.speech_language.as_deref(), Some("ru"));
    // When the saved settings cannot be read, the start ends as it does
    // after Cancel.
    ask(&mut view, [8; 16]);
    view.ask_consent_again(None);
    let prep = view.preparation.as_ref().unwrap();
    assert!(!prep.submitting && prep.pending_start.is_none());
    assert!(!view.cloud_speech.awaiting_consent());
}

#[test]
fn guide_ignores_retired_buttons_for_returning_users_and_active_meetings() {
    let mut view = first_run();
    view.session_running = true;
    navigate(&mut view, Action::SetUpAudio, SetupPage::Welcome);
    view.session_running = false;
    view.preparation.as_mut().unwrap().page = SetupPage::initial(true);
    navigate(&mut view, Action::SetUpAudio, SetupPage::Preparation);
    navigate(&mut view, Action::ConnectAi, SetupPage::Preparation);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Preparation);
    assert!(!view.preparation.as_ref().unwrap().transcription_only);
}

#[test]
fn returning_start_does_not_silently_drop_a_missing_app_or_microphone() {
    let mut view = guide_with_local_speech();
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    prep.choices.system_audio = MeetingSystemAudio::Application {
        bundle_id: "closed.app".into(),
    };
    assert!(!view.can_request_start());
    let prep = view.preparation.as_mut().unwrap();
    prep.choices.system_audio = MeetingSystemAudio::AllSystemAudio;
    prep.inventory.default_microphone = false;
    assert!(!view.can_request_start());
    choose_in_panel(&mut view, Choice::Microphone(MeetingMicrophone::Off));
    assert!(view.can_request_start());
}

#[test]
fn returning_footer_guides_recovery_and_keeps_one_pending_start() {
    let mut view = guide_with_local_speech();
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    prep.choices.microphone = MeetingMicrophone::Off;
    let status = |view: &PanelView| {
        let prep = view.preparation.as_ref().unwrap();
        drop(setup::start_footer(prep, view, None));
        setup::start_status(prep, view)
    };
    assert!(status(&view).contains("microphone"));
    assert!(view.start_prepared().is_none());
    choose_in_panel(
        &mut view,
        Choice::Microphone(MeetingMicrophone::SystemDefault),
    );
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = false;
    assert!(status(&view).contains("Refresh"));
    let prep = view.preparation.as_mut().unwrap();
    prep.inventory.default_microphone = true;
    prep.model.as_mut().unwrap().set_state(ModelState::Missing);
    assert!(status(&view).contains("speech"));
    assert!(view.start_prepared().is_none());
    view.preparation
        .as_mut()
        .unwrap()
        .model
        .as_mut()
        .unwrap()
        .set_state(ModelState::Ready);
    assert_eq!(status(&view), "Nothing is heard until you start.");
    let Some(PanelEvent::StartPrepared(start)) = view.start_prepared() else {
        panic!("missing prepared start")
    };
    assert_eq!(status(&view), "Starting…");
    assert!(view.start_prepared().is_none());
    assert_eq!(
        view.preparation.as_ref().unwrap().pending_start,
        Some(start.request_id)
    );
}

#[test]
fn return_starts_nothing_over_the_only_copy_of_a_transcript() {
    use freely_mac_host::protocol::{SessionSnapshot, SessionStatus, TranscriptLine};
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(matches!(
        view.page_step(),
        Some(crate::Message::RequestStartPrepared)
    ));
    let meeting = SessionSnapshot {
        status: SessionStatus::Running,
        capture_ready: true,
        transcript: vec![TranscriptLine {
            source: "You".into(),
            text: "We ship on Friday.".into(),
            timing: None,
            scene: None,
        }],
        transcript_segments: 1,
        ..Default::default()
    };
    view.update_session(true, meeting);
    view.update_session(
        false,
        SessionSnapshot {
            status: SessionStatus::Failed,
            ..Default::default()
        },
    );
    // The key was meant for the question field, which is gone. The button
    // still starts a meeting.
    assert!(view.can_request_start());
    assert!(view.page_step().is_none());
}

#[test]
fn an_open_settings_window_says_why_start_waits_and_offers_the_way_back() {
    use crate::settings_window::{SettingsControl, SettingsScope};
    use crate::view::SettingsSurface;
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(view.can_request_start());
    assert!(!view.settings_hold_setup());
    assert!(view.show_settings_control().is_none());

    let id = gpui::WindowId::from(1);
    view.settings = Some(SettingsSurface::new(id, SettingsScope::Preparation));
    assert!(view.settings_hold_setup());
    assert!(!view.can_request_start());
    assert!(view.start_prepared().is_none());
    // The way back is bound to the window that holds the choices.
    assert!(matches!(
        view.show_settings_control(),
        Some(SettingsControl::Show(shown)) if shown == id
    ));
    assert!(SettingsControl::Show(id).window_id() == id);
    for (language, reason) in [
        (
            MeetingLanguage::English,
            "Close Settings to start the meeting",
        ),
        (
            MeetingLanguage::Russian,
            "Закройте настройки, чтобы начать встречу",
        ),
    ] {
        view.preparation
            .as_mut()
            .unwrap()
            .choices
            .interface_language = language;
        let prep = view.preparation.as_ref().unwrap();
        assert_eq!(setup::start_status(prep, &view), reason);
        // The footer draws the reason, Show Settings and the disabled Start.
        drop(setup::start_footer(prep, &view, None));
        assert!(controls::show_settings_button(prep, &view, None).is_some());
    }
    // The page's own choices wait, dimmed, while Settings holds them.
    let held = |view: &PanelView, value: &Choice| {
        speech::ChoiceList {
            prep: view.preparation.as_ref().unwrap(),
            origin: ModelControlOrigin::Preparation,
            accessibility: None,
            send: &view.send,
            held: view.settings_hold_setup(),
        }
        .inert(value)
    };
    assert!(held(&view, &Choice::ToggleSection(Section::Audio)));
    assert!(held(&view, &Choice::OpenNotes));
    // Review says the same and offers the same way back.
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Ready);
    let prep = view.preparation.as_ref().unwrap();
    drop(render_guide(prep, &view, None, None));
    assert_eq!(
        setup::start_status(prep, &view),
        "Закройте настройки, чтобы начать встречу"
    );
    // Guide actions wait too, as the runtime refuses them.
    assert!(view.setup_primary_action().is_none());
    // A start in progress keeps its own words and no extra action.
    view.preparation.as_mut().unwrap().submitting = true;
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(setup::start_status(prep, &view), "Запуск…");
    assert!(controls::show_settings_button(prep, &view, None).is_none());
    view.preparation.as_mut().unwrap().submitting = false;

    // Closing Settings brings Start back, and nothing is held.
    view.settings = None;
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(view.can_request_start());
    assert!(view.show_settings_control().is_none());
    assert!(!held(&view, &Choice::ToggleSection(Section::Audio)));
    // A meeting's own Settings never holds Prepare.
    view.settings = Some(SettingsSurface::new(id, SettingsScope::MeetingPrivacy));
    view.session_running = true;
    assert!(!view.settings_hold_setup());
    assert!(view.show_settings_control().is_none());
}

#[test]
fn every_guide_step_says_it_waits_for_settings_and_offers_the_way_back() {
    use crate::settings_window::SettingsScope;
    use crate::view::SettingsSurface;
    let mut view = guide_with_local_speech();
    let id = gpui::WindowId::from(1);
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        let reason = match language {
            MeetingLanguage::English => "Close Settings to continue",
            MeetingLanguage::Russian => "Закройте настройки, чтобы продолжить",
        };
        for percent in [100, 200] {
            view.text_size.saved = percent;
            for page in [
                SetupPage::Welcome,
                SetupPage::Audio,
                SetupPage::Speech,
                SetupPage::Models,
                SetupPage::Answers,
                SetupPage::AnswerConnections,
            ] {
                let prep = view.preparation.as_mut().unwrap();
                prep.choices.interface_language = language;
                prep.change_page(page);
                view.settings = None;
                assert_eq!(
                    guide::settings_wait(view.preparation.as_ref().unwrap(), &view),
                    None
                );
                view.settings = Some(SettingsSurface::new(id, SettingsScope::Preparation));
                let prep = view.preparation.as_ref().unwrap();
                // The footer says why and offers Show Settings; every
                // control of the step is drawn disabled.
                assert_eq!(guide::settings_wait(prep, &view), Some(reason));
                assert!(controls::show_settings_button(prep, &view, None).is_some());
                drop(render_guide(prep, &view, None, None));
                // The runtime refuses the step's actions while Settings is
                // open, which is why they are drawn disabled.
                assert!(view.setup_primary_action().is_none());
                assert!(view.activate_welcome(Action::Back(page)).is_none());
                assert_eq!(view.preparation.as_ref().unwrap().page, page);
            }
        }
    }
    // Review says it through Start's own reason, and a start in progress
    // keeps its own words.
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Ready);
    assert_eq!(
        guide::settings_wait(view.preparation.as_ref().unwrap(), &view),
        None
    );
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Audio);
    view.preparation.as_mut().unwrap().submitting = true;
    assert_eq!(
        guide::settings_wait(view.preparation.as_ref().unwrap(), &view),
        None
    );
}

#[test]
fn every_guide_page_opens_with_a_waiting_message() {
    use gpui::ParentElement;
    // Every guide page builds with a notice above its body.
    let mut view = guide_with_local_speech();
    for page in [
        SetupPage::Welcome,
        SetupPage::Audio,
        SetupPage::Speech,
        SetupPage::Answers,
        SetupPage::Ready,
    ] {
        view.preparation.as_mut().unwrap().change_page(page);
        let notice = gpui::div().child("Notice");
        drop(render_guide(
            view.preparation.as_ref().unwrap(),
            &view,
            None,
            Some(notice),
        ));
    }
}

#[test]
fn queued_start_must_not_submit_a_meeting_from_behind_an_editor() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.session_running = false;
    let prep = view.preparation.as_mut().unwrap();
    prep.page = SetupPage::Preparation;
    prep.inventory.default_microphone = true;
    view.cloud_speech.saved = Some(freely_storage::CloudSpeechSettings::new_openai_compatible(
        freely_storage::CompatibleSpeechEndpoint::new(
            "https://test.example/v1/audio/transcriptions",
            freely_storage::CompatibleSpeechAuthentication::NoAuth,
        )
        .unwrap(),
        "test-model".into(),
    ));
    assert!(prep.can_start(true));
    view.api_answers.as_mut().unwrap().open = true;
    assert!(view.start_prepared().is_none());
    assert!(!view.preparation.as_ref().unwrap().submitting);
}

#[test]
fn the_sun_waits_only_when_the_meeting_can_start() {
    use freely_desktop::horizon::Phase;
    let mut view = guide_with_local_speech();
    select_local_provider(&mut view);
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    assert!(view.can_request_start());
    assert!(view.landscape().phase == Phase::Ready);
    // It stays while the start is on its way.
    view.preparation.as_mut().unwrap().submitting = true;
    assert!(view.landscape().phase == Phase::Ready);
    // What is missing keeps it down, although AI answers are set up.
    let prep = view.preparation.as_mut().unwrap();
    prep.submitting = false;
    prep.model = Some(ModelPreparation::new(None, ModelState::Missing));
    assert!(view.has_answer_connection());
    assert!(view.landscape().phase == Phase::Calm);
}

#[test]
fn transcription_opt_out_survives_cancel_and_failure_until_the_matching_start() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.session_running = false;
    let prep = view.preparation.as_mut().unwrap();
    prep.page = SetupPage::Preparation;
    view.apply_setup_choice(SetupChoice {
        origin: ModelControlOrigin::Preparation,
        revision: 0,
        value: Choice::TranscriptionOnly(true),
    });
    let prep = view.preparation.as_mut().unwrap();
    assert!(prep.transcription_only);
    prep.pending_start = Some([1; 16]);
    prep.session_started();
    assert!(prep.transcription_only);
    prep.pending_start = Some([2; 16]);
    prep.capture_ready([1; 16]);
    assert!(prep.transcription_only);
    prep.capture_ready([2; 16]);
    assert!(!prep.transcription_only);
}

#[test]
fn stale_setup_actions_cannot_broaden_capture_or_change_a_running_meeting() {
    let mut view = crate::view::tests::active_panel(Default::default());
    let choice = SetupChoice {
        origin: ModelControlOrigin::Preparation,
        revision: 0,
        value: Choice::SystemAudio(MeetingSystemAudio::AllSystemAudio),
    };
    let selected = |view: &PanelView| {
        view.preparation
            .as_ref()
            .unwrap()
            .choices
            .system_audio
            .clone()
    };
    view.preparation.as_mut().unwrap().page = SetupPage::Preparation;
    view.apply_setup_choice(choice.clone());
    assert_eq!(selected(&view), MeetingSystemAudio::Off);
    view.session_running = false;
    view.preparation.as_mut().unwrap().choice_revision = 1;
    view.apply_setup_choice(choice.clone());
    assert_eq!(selected(&view), MeetingSystemAudio::Off);
    view.apply_setup_choice(SetupChoice {
        revision: 1,
        ..choice
    });
    assert_eq!(selected(&view), MeetingSystemAudio::AllSystemAudio);
}

fn whisper_selection() -> DesktopLocalSpeechModel {
    DesktopLocalSpeechModel::Whisper {
        model_id: whisper_models().unwrap()[0].manifest().id.clone(),
    }
}

fn apply(view: &mut PanelView, value: Choice) -> Option<DesktopLocalSpeechModel> {
    let revision = view.preparation.as_ref().unwrap().choice_revision;
    view.apply_setup_choice(SetupChoice {
        origin: ModelControlOrigin::Preparation,
        revision,
        value,
    })
}

#[test]
fn meeting_apps_rank_known_apps_first_and_show_bundle_ids_only_for_shared_names() {
    let app = |bundle_id: &str, name: &str| AudioApplication {
        pid: 1,
        bundle_id: bundle_id.into(),
        name: name.into(),
    };
    let mut applications = vec![
        app("com.example.recorder", "Recorder"),
        app("com.google.Chrome", "Google Chrome"),
        app("com.example.alpha", "Alpha"),
        app("us.zoom.xos", "zoom.us"),
        app("com.microsoft.teams2", "Microsoft Teams"),
    ];
    sort_applications(&mut applications);
    let order: Vec<_> = applications.iter().map(|app| app.name.as_str()).collect();
    assert_eq!(
        order,
        [
            "zoom.us",
            "Microsoft Teams",
            "Google Chrome",
            "Alpha",
            "Recorder"
        ]
    );
    assert_eq!(
        known_app("com.google.Chrome", "Google Chrome").map(|(_, kind)| kind),
        Some(AppKind::Browser)
    );
    // A browser-installed Google Meet app is recognised by its name.
    assert_eq!(
        known_app("com.google.Chrome.app.meet", "Google Meet").map(|(_, kind)| kind),
        Some(AppKind::Meeting)
    );
    let inventory = SourceInventory {
        default_microphone: false,
        default_name: None,
        closed: Default::default(),
        microphones: Vec::new(),
        applications: vec![
            app("com.example.one", "Notes"),
            app("com.example.two", "Notes"),
            app("com.example.three", "Recorder"),
        ],
    };
    assert_eq!(
        inventory.app_label(&inventory.applications[0]),
        "Notes (com.example.one)"
    );
    assert_eq!(inventory.app_label(&inventory.applications[2]), "Recorder");
}

#[test]
fn start_failures_explain_host_errors_in_the_users_language() {
    use super::controls::{shown_failure, start_failure, Recovery};
    let known = start_failure(
        "Sleep interrupted meeting preparation. Start the meeting again.",
        MeetingLanguage::Russian,
    );
    assert_eq!(known.title, "Запуск прервался");
    assert_eq!(known.recoveries, [Recovery::Retry]);
    let notes = start_failure(
        "Сократите заметки или закреплённые факты.",
        MeetingLanguage::English,
    );
    assert_eq!(notes.recoveries, [Recovery::OpenNotes]);
    // A changed connection offers Refresh settings and names it.
    let changed = start_failure(
        "The AI connection changed. Hide and reopen Freely to review it or choose transcription only.",
        MeetingLanguage::English,
    );
    assert_eq!(
        changed.recoveries,
        [Recovery::ReloadSettings, Recovery::TranscriptionOnly]
    );
    assert!(
        changed.body.starts_with("Refresh settings"),
        "{}",
        changed.body
    );
    assert!(!changed.body.contains("reopen"), "{}", changed.body);
    // Unknown host text stays in diagnostics; the banner speaks Russian.
    let unknown = start_failure("Unexpected host detail 42", MeetingLanguage::Russian);
    assert_eq!(unknown.title, "Не удалось начать встречу");
    assert!(!unknown.body.contains("Unexpected"), "{}", unknown.body);
    assert_eq!(unknown.recoveries, [Recovery::Retry, Recovery::Diagnostics]);
    // Raw launch detail stays in diagnostics, not in the banner.
    let launch = start_failure(
        "Freely session launch: No such file or directory (os error 2)",
        MeetingLanguage::English,
    );
    assert_eq!(launch.title, "The meeting didn't start");
    assert!(!launch.body.contains("os error"), "{}", launch.body);
    assert_eq!(launch.recoveries, [Recovery::Retry, Recovery::Diagnostics]);
    // After a meeting ran, its own errors are not a failed start: a crash
    // says the meeting stopped, anything else stays with that meeting.
    let crashed = shown_failure(
        "Freely session exited unexpectedly",
        MeetingLanguage::English,
        true,
    )
    .unwrap();
    assert_eq!(crashed.title, "The meeting stopped unexpectedly");
    assert_eq!(crashed.recoveries, [Recovery::Diagnostics]);
    assert!(shown_failure("Answer provider timed out", MeetingLanguage::English, true).is_none());
    // A provider Freely could not confirm had stopped is named after the
    // meeting, never hidden or called a failed start.
    let plan = shown_failure(
        "Could not confirm that ChatGPT Plan stopped sending requests.",
        MeetingLanguage::Russian,
        true,
    )
    .unwrap();
    assert_eq!(plan.title, "Не удалось подтвердить остановку ChatGPT");
    assert_eq!(plan.recoveries, [Recovery::Diagnostics]);
    // The host puts a slow cleanup on its own line before the error the
    // meeting ended with; the more serious line wins.
    let grok = shown_failure(
        &format!(
            "Meeting cleanup exceeded two seconds.\n{}",
            freely_mac_host::protocol::GROK_RETIREMENT_UNCONFIRMED
        ),
        MeetingLanguage::English,
        true,
    )
    .unwrap();
    assert_eq!(grok.title, "Couldn't confirm that Grok Build stopped");
    let slow_crash = shown_failure(
        "Завершение встречи заняло больше двух секунд.\nFreely session exited unexpectedly",
        MeetingLanguage::Russian,
        true,
    )
    .unwrap();
    assert_eq!(slow_crash.title, "Встреча прервалась");
    let slow = shown_failure(
        "Meeting cleanup exceeded two seconds.",
        MeetingLanguage::English,
        true,
    )
    .unwrap();
    assert_eq!(slow.title, "The meeting was slow to close");
    assert_eq!(slow.recoveries, [Recovery::Diagnostics]);
    // Enable extra shortcuts reports through the same error, at any time.
    let shortcuts =
        "For additional global shortcuts, allow Freely in macOS Accessibility and try again.";
    for ran in [false, true] {
        let failure = shown_failure(shortcuts, MeetingLanguage::Russian, ran).unwrap();
        assert_eq!(
            failure.title,
            "Для дополнительных сочетаний нужен универсальный доступ"
        );
        assert!(failure.recoveries.is_empty());
    }
}

#[test]
fn speech_step_names_the_actual_blocker_beside_a_disabled_continue() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    let reason_for = |view: &mut PanelView, state| {
        view.preparation.as_mut().unwrap().model = Some(ModelPreparation::new(None, state));
        guide::speech_reason(view.preparation.as_ref().unwrap(), view)
    };
    assert_eq!(
        reason_for(&mut view, ModelState::Missing),
        "Download the speech model first"
    );
    assert_eq!(
        reason_for(&mut view, ModelState::Cancelling),
        "Stopping the download…"
    );
    for state in [ModelState::Unavailable, ModelState::EngineUnavailable] {
        assert_eq!(
            reason_for(&mut view, state),
            "Choose another speech model first"
        );
    }
}

#[test]
fn review_detour_returns_to_review_with_the_reviewed_ai_answer() {
    let mut view = guide_with_local_speech();
    select_local_provider(&mut view);
    navigate(&mut view, Action::UseAi, SetupPage::Ready);
    let reviewed = view.preparation.as_ref().unwrap().reviewed_answer.clone();
    assert!(reviewed.is_some());
    navigate(&mut view, Action::ReviewSpeech, SetupPage::Speech);
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Ready);
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(prep.reviewed_answer, reviewed);
    assert!(!prep.transcription_only);
    assert!(prep.review_detour.is_none());
    // Back leads there too, from every step that Review opened, and decides
    // nothing.
    for (open, page) in [
        (Action::ReviewAudio, SetupPage::Audio),
        (Action::ReviewSpeech, SetupPage::Speech),
        (Action::ReviewAnswers, SetupPage::Answers),
    ] {
        navigate(&mut view, open, page);
        navigate(&mut view, Action::Back(page), SetupPage::Ready);
        let prep = view.preparation.as_ref().unwrap();
        assert_eq!(prep.reviewed_answer, reviewed);
        assert!(!prep.transcription_only);
        assert!(prep.review_detour.is_none());
    }
    // A look at the other services keeps the way back.
    navigate(&mut view, Action::ReviewAnswers, SetupPage::Answers);
    navigate(&mut view, Action::ConnectAi, SetupPage::AnswerConnections);
    navigate(
        &mut view,
        Action::Back(SetupPage::AnswerConnections),
        SetupPage::Answers,
    );
    navigate(
        &mut view,
        Action::Back(SetupPage::Answers),
        SetupPage::Ready,
    );
    // Only a decision changes the decision.
    navigate(&mut view, Action::ReviewAnswers, SetupPage::Answers);
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.as_ref().unwrap();
    assert!(prep.transcription_only && prep.reviewed_answer.is_none());
    // From Review itself, Back goes through the guide.
    navigate(
        &mut view,
        Action::Back(SetupPage::Ready),
        SetupPage::Answers,
    );
    navigate(
        &mut view,
        Action::Back(SetupPage::Answers),
        SetupPage::Speech,
    );
    navigate(&mut view, Action::ReviewAnswers, SetupPage::Speech);
}

#[test]
fn speech_language_follows_only_a_visible_local_whisper_choice() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    let language = |view: &PanelView| {
        view.preparation
            .as_ref()
            .unwrap()
            .choices
            .speech_language
            .clone()
    };
    // Parakeet has no language choice.
    apply(&mut view, Choice::SpeechLanguage(WhisperLanguage::Russian));
    assert_eq!(language(&view), None);
    view.preparation.as_mut().unwrap().local_speech = whisper_selection();
    apply(&mut view, Choice::SpeechLanguage(WhisperLanguage::Russian));
    assert_eq!(language(&view).as_deref(), Some("ru"));
    // Settings saves its own copy through its guarded control.
    let revision = view.preparation.as_ref().unwrap().choice_revision;
    view.apply_setup_choice(SetupChoice {
        origin: ModelControlOrigin::Settings(gpui::WindowId::from(1)),
        revision,
        value: Choice::SpeechLanguage(WhisperLanguage::Auto),
    });
    assert_eq!(language(&view).as_deref(), Some("ru"));
    // The Audio page has no language control.
    navigate(&mut view, Action::Back(SetupPage::Speech), SetupPage::Audio);
    apply(&mut view, Choice::SpeechLanguage(WhisperLanguage::English));
    assert_eq!(language(&view).as_deref(), Some("ru"));
}

#[test]
fn switching_models_during_a_download_needs_confirmation() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::ChooseModel, SetupPage::Models);
    let progress = freely_stt::ModelInstallProgress {
        phase: "Downloading model".into(),
        completed_bytes: 42,
        total_bytes: 100,
    };
    view.preparation.as_mut().unwrap().model =
        Some(ModelPreparation::new(None, ModelState::Progress(progress)));
    let whisper = whisper_selection();
    assert!(apply(&mut view, Choice::Model(whisper.clone())).is_none());
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(prep.local_speech, DesktopLocalSpeechModel::Parakeet);
    assert_eq!(prep.pending_switch(), Some(&whisper));
    // The question may stand under the edge, so the page moves to it once.
    assert!(prep.show_model_note.take());
    drop(render_guide(prep, &view, None, None));
    assert!(apply(&mut view, Choice::KeepModel).is_none());
    let prep = view.preparation.as_ref().unwrap();
    assert!(prep.pending_model.is_none() && !prep.show_model_note.get());
    // A stale confirmation without a pending switch does nothing.
    assert!(apply(&mut view, Choice::ConfirmModel(whisper.clone())).is_none());
    assert!(apply(&mut view, Choice::Model(whisper.clone())).is_none());
    // A build without Whisper keeps the model it has.
    assert_eq!(
        apply(&mut view, Choice::ConfirmModel(whisper.clone())),
        WHISPER_ENGINE_LINKED.then_some(whisper)
    );
}

#[test]
fn return_key_uses_the_page_primary_only_when_it_is_available() {
    let mut view = first_run();
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Welcome(Action::SetUpAudio))
    ));
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    assert!(view.setup_primary_action().is_none());
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Welcome(Action::ConfirmAudio))
    ));
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    view.preparation.as_mut().unwrap().model =
        Some(ModelPreparation::new(None, ModelState::Missing));
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Model(_))
    ));
    view.preparation.as_mut().unwrap().model = Some(ModelPreparation::new(None, ModelState::Ready));
    navigate(&mut view, Action::ConfirmSpeech, SetupPage::Answers);
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Welcome(Action::ConnectAi))
    ));
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    assert!(matches!(
        view.setup_primary_action(),
        Some(PrimaryAction::Start)
    ));
    assert!(matches!(
        PrimaryAction::Start.message(),
        Message::RequestStartPrepared
    ));
    view.session_running = true;
    assert!(view.setup_primary_action().is_none());
}

#[test]
fn return_takes_the_step_of_the_page_or_editor_on_screen() {
    use crate::native::meeting_accessibility::Choice as Pressed;
    use crate::view::chatgpt_settings::Action as ChatGpt;
    let mut view = first_run();
    let welcome = |step| matches!(step, Some(Message::Welcome(Action::SetUpAudio)));
    assert!(welcome(view.page_step()));
    // An editor covers the page, so only what the editor offers counts. A
    // question, a permission or a waiting step offers nothing.
    view.chatgpt_settings.open = true;
    assert!(view.page_step().is_none());
    let sign_in = Pressed::ChatGpt(ChatGpt::NewAccount);
    view.on_return.note(Some(sign_in));
    assert!(matches!(
        view.page_step(),
        Some(Message::ChatGptSettings(ChatGpt::NewAccount))
    ));
    view.session_running = true;
    assert!(view.page_step().is_none());
    view.session_running = false;
    view.chatgpt_settings.open = false;
    assert!(welcome(view.page_step()));
}

#[test]
fn prepare_summary_names_each_decision_with_its_own_status() {
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    let spoken =
        |view: &PanelView| setup::Summary::new(view.preparation.as_ref().unwrap(), view).spoken();
    // What is fine is said once, in human words, without a status.
    assert_eq!(
        spoken(&view),
        "Audio: Only you. The others won't be written down.\n\
         Transcription: On this Mac · Parakeet\n\
         AI answers: Off · transcription only\n\
         Meeting notes: None · only AI answers use them"
    );
    let unfinished = |view: &PanelView| {
        setup::Summary::new(view.preparation.as_ref().unwrap(), view).unfinished()
    };
    assert!(!unfinished(&view));
    let set_model = |view: &mut PanelView, state| {
        view.preparation
            .as_mut()
            .unwrap()
            .model
            .as_mut()
            .unwrap()
            .set_state(state)
    };
    // A check at launch says so in its row and does not alarm the page.
    set_model(&mut view, ModelState::Checking);
    assert!(spoken(&view).contains("Transcription: Checking the speech model…"));
    assert!(!unfinished(&view));
    set_model(&mut view, ModelState::Missing);
    assert!(spoken(&view).contains("Transcription: Parakeet isn't downloaded yet"));
    assert!(unfinished(&view));
    choose_in_panel(&mut view, Choice::ToggleSection(Section::Speech));
    assert_eq!(
        view.preparation.as_ref().unwrap().expanded,
        Some(Section::Speech)
    );
    // The same choice folds the section again, so its node never changes.
    choose_in_panel(&mut view, Choice::ToggleSection(Section::Speech));
    assert_eq!(view.preparation.as_ref().unwrap().expanded, None);
    choose_in_panel(&mut view, Choice::ToggleSection(Section::Speech));
    view.preparation
        .as_mut()
        .unwrap()
        .choices
        .interface_language = MeetingLanguage::Russian;
    assert!(spoken(&view).contains("Расшифровка: Parakeet ещё не загружена"));
}

#[test]
fn all_system_audio_turns_off_after_each_meeting_and_prepare_offers_it_again() {
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    prep.choices.system_audio = MeetingSystemAudio::AllSystemAudio;
    prep.session_ended();
    // The privacy reset stays, and Prepare says so until a source is chosen.
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
    assert!(prep.offers_all_system_audio());
    let spoken = setup::Summary::new(view.preparation.as_ref().unwrap(), &view).spoken();
    assert!(spoken.contains("Audio: "), "{spoken}");
    assert!(apply(&mut view, Choice::RestoreAllSystemAudio).is_none());
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(
        prep.choices.system_audio,
        MeetingSystemAudio::AllSystemAudio
    );
    assert!(!prep.offers_all_system_audio());
    // A stale restore after another choice changes nothing.
    assert!(apply(&mut view, Choice::SystemAudio(MeetingSystemAudio::Off)).is_none());
    assert!(apply(&mut view, Choice::RestoreAllSystemAudio).is_none());
    assert_eq!(
        view.preparation.as_ref().unwrap().choices.system_audio,
        MeetingSystemAudio::Off
    );
    // Choosing a source ends the notice as well.
    let prep = view.preparation.as_mut().unwrap();
    prep.choices.system_audio = MeetingSystemAudio::AllSystemAudio;
    prep.session_ended();
    assert!(prep.offers_all_system_audio());
    assert!(apply(&mut view, Choice::SystemAudio(MeetingSystemAudio::Off)).is_none());
    assert!(!view.preparation.as_ref().unwrap().offers_all_system_audio());
    // The Review page draws the notice and its restore button.
    let prep = view.preparation.as_mut().unwrap();
    prep.choices.system_audio = MeetingSystemAudio::AllSystemAudio;
    prep.session_ended();
    prep.change_page(SetupPage::Ready);
    drop(render_guide(
        view.preparation.as_ref().unwrap(),
        &view,
        None,
        None,
    ));
}

#[test]
fn a_saved_all_system_audio_reset_at_launch_shows_the_same_notice() {
    let choices = |system_audio| MeetingPreparation {
        onboarding_completed: true,
        interface_language: MeetingLanguage::English,
        speech_language: None,
        microphone: MeetingMicrophone::SystemDefault,
        system_audio,
    };
    let launched = |system_audio, reset| {
        Preparation::new(
            choices(system_audio),
            DesktopLocalSpeechModel::default(),
            SetupPage::Welcome,
            None,
        )
        .with_system_audio_reset(reset)
    };
    // The host turned the saved choice off and said so.
    let prep = launched(MeetingSystemAudio::Off, true);
    assert_eq!(prep.choices.system_audio, MeetingSystemAudio::Off);
    assert!(prep.offers_all_system_audio());
    // Nothing was reset, or the source is a chosen app: no notice.
    assert!(!launched(MeetingSystemAudio::Off, false).offers_all_system_audio());
    let app = MeetingSystemAudio::Application {
        bundle_id: "org.example.Meeting".into(),
    };
    assert!(!launched(app, true).offers_all_system_audio());
    // Prepare offers the same one-step restore as after a meeting.
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.take().unwrap();
    view.preparation = Some(prep.with_system_audio_reset(true));
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(view.preparation.as_ref().unwrap().offers_all_system_audio());
    assert!(apply(&mut view, Choice::RestoreAllSystemAudio).is_none());
    let prep = view.preparation.as_ref().unwrap();
    assert_eq!(
        prep.choices.system_audio,
        MeetingSystemAudio::AllSystemAudio
    );
    assert!(!prep.offers_all_system_audio());
}

#[test]
fn prepare_rows_read_as_the_page_shows_them_and_as_expanded_once_open() {
    use crate::native::meeting_accessibility::ControlState;
    assert_eq!(setup::disclosure_name("Готово", "Звук"), "Готово · Звук");
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    let expanded = |view: &PanelView, value: &Choice| {
        let list = speech::ChoiceList {
            prep: view.preparation.as_ref().unwrap(),
            origin: ModelControlOrigin::Preparation,
            accessibility: None,
            send: &view.send,
            held: view.settings_hold_setup(),
        };
        // The name never carries the state; AXExpanded does.
        assert_eq!(list.spoken(value, "Done · Audio"), "Done · Audio");
        list.expanded(value)
    };
    let audio = Choice::ToggleSection(Section::Audio);
    assert!(!expanded(&view, &audio));
    choose_in_panel(&mut view, audio.clone());
    assert!(expanded(&view, &audio));
    assert_ne!(
        ControlState::disclosure(true),
        ControlState::disclosure(false)
    );
    assert!(!expanded(&view, &Choice::ToggleAllModels));
    choose_in_panel(&mut view, Choice::ToggleAllModels);
    assert!(expanded(&view, &Choice::ToggleAllModels));
}

#[test]
fn a_meeting_without_ai_reads_off_rather_than_ready() {
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        view.preparation
            .as_mut()
            .unwrap()
            .choices
            .interface_language = language;
        let spoken = setup::Summary::new(view.preparation.as_ref().unwrap(), &view).spoken();
        let expected = text(
            language,
            "AI answers: Off · transcription only",
            "Ответы ИИ: Выкл. · только расшифровка",
        );
        assert!(spoken.contains(expected), "{spoken}");
        let ready = text(language, "Ready", "Готово");
        assert!(!spoken.contains(ready), "{spoken}");
    }
}

#[test]
fn interface_language_applies_at_once_and_says_when_it_is_saved() {
    let mut view = first_run();
    let prep = view.preparation.as_mut().unwrap();
    assert_eq!(prep.language_save, LanguageSave::Unchanged);
    assert!(!prep.set_interface_language(prep.choices.interface_language));
    let other = match prep.choices.interface_language {
        MeetingLanguage::English => MeetingLanguage::Russian,
        MeetingLanguage::Russian => MeetingLanguage::English,
    };
    assert!(prep.set_interface_language(other));
    assert_eq!(prep.choices.interface_language, other);
    // Unit tests never write the real settings file, so the choice waits
    // for the next Start and Settings says so.
    assert_eq!(prep.language_save, LanguageSave::WithNextStart);
    let request = [9; 16];
    prep.pending_start = Some(request);
    prep.capture_ready(request);
    assert_eq!(prep.language_save, LanguageSave::Unchanged);
}

#[test]
fn a_failed_start_keeps_its_banner_and_a_crash_after_capture_does_not_say_start() {
    let mut view = guide_with_local_speech();
    let prep = view.preparation.as_mut().unwrap();
    // The helper exited before capture: this was a failed start.
    prep.pending_start = Some([4; 16]);
    prep.session_ended();
    assert!(!prep.meeting_ran);
    // A meeting that reached capture ran.
    prep.pending_start = Some([5; 16]);
    prep.capture_ready([5; 16]);
    prep.session_ended();
    assert!(prep.meeting_ran);
    // Dismissing hides this error until the next start.
    view.session.error = Some("Freely session exited unexpectedly".into());
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(apply(&mut view, Choice::DismissStartError).is_none());
    assert_eq!(
        view.preparation
            .as_ref()
            .unwrap()
            .dismissed_error
            .as_deref(),
        Some("Freely session exited unexpectedly")
    );
}

#[test]
fn a_model_switch_question_belongs_to_the_download_it_would_stop() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::ChooseModel, SetupPage::Models);
    let progress = || {
        ModelState::Progress(freely_stt::ModelInstallProgress {
            phase: "Downloading model".into(),
            completed_bytes: 42,
            total_bytes: 100,
        })
    };
    view.preparation.as_mut().unwrap().model = Some(ModelPreparation::new(None, progress()));
    let whisper = whisper_selection();
    assert!(apply(&mut view, Choice::Model(whisper.clone())).is_none());
    assert_eq!(
        view.preparation.as_ref().unwrap().pending_switch(),
        Some(&whisper)
    );
    // The download ends and a later one starts: the old question is gone.
    let model = view.preparation.as_mut().unwrap().model.as_mut().unwrap();
    model.set_state(ModelState::Missing);
    model.set_state(progress());
    assert!(view
        .preparation
        .as_ref()
        .unwrap()
        .pending_switch()
        .is_none());
    assert!(apply(&mut view, Choice::ConfirmModel(whisper)).is_none());
}

#[test]
fn toggle_choices_keep_one_value_for_both_states() {
    let mut view = first_run();
    navigate(&mut view, Action::SetUpAudio, SetupPage::Audio);
    view.preparation
        .as_mut()
        .unwrap()
        .inventory
        .default_microphone = true;
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
    navigate(&mut view, Action::ChooseModel, SetupPage::Models);
    let shown = |view: &PanelView| view.preparation.as_ref().unwrap().all_whisper_variants;
    let before = shown(&view);
    choose_in_panel(&mut view, Choice::ToggleAllModels);
    assert_eq!(shown(&view), !before);
    choose_in_panel(&mut view, Choice::ToggleAllModels);
    assert_eq!(shown(&view), before);
}

#[test]
fn a_problem_with_the_audio_speaks_inside_its_own_row() {
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    let prep = view.preparation.as_mut().unwrap();
    prep.change_page(SetupPage::Preparation);
    prep.inventory = SourceInventory {
        default_microphone: true,
        default_name: Some("MacBook Pro Microphone".into()),
        closed: Default::default(),
        microphones: Vec::new(),
        applications: vec![AudioApplication {
            pid: 1,
            bundle_id: "com.apple.finder".into(),
            name: "Finder".into(),
        }],
    };
    let app = |bundle_id: &str| MeetingSystemAudio::Application {
        bundle_id: bundle_id.into(),
    };
    let row = |view: &mut PanelView, microphone, system_audio| {
        let prep = view.preparation.as_mut().unwrap();
        prep.choices.microphone = microphone;
        prep.choices.system_audio = system_audio;
        let summary = setup::Summary::new(view.preparation.as_ref().unwrap(), view);
        let state = summary.audio.shown.state.clone();
        let audio = summary.spoken().lines().next().unwrap().to_owned();
        (audio, state, view.can_request_start())
    };
    let default = MeetingMicrophone::SystemDefault;
    assert_eq!(
        row(&mut view, default.clone(), app("com.apple.finder")),
        (
            "Audio: System default microphone · Finder".into(),
            page::RowState::Fine,
            true
        )
    );
    // One side only is a choice, and it is named.
    assert_eq!(
        row(&mut view, MeetingMicrophone::Off, app("com.apple.finder")).0,
        "Audio: Finder · microphone off"
    );
    for (microphone, system_audio, words) in [
        (
            MeetingMicrophone::Off,
            MeetingSystemAudio::Off,
            "Choose a microphone or meeting audio",
        ),
        // An app is named even though it is not running.
        (default, app("com.apple.TextEdit"), "TextEdit isn't open"),
        (
            MeetingMicrophone::Device { uid: "gone".into() },
            MeetingSystemAudio::Off,
            "Your microphone isn't connected",
        ),
    ] {
        let (spoken, state, can_start) = row(&mut view, microphone, system_audio);
        assert_eq!(spoken, format!("Audio: {words}"));
        assert_eq!(
            state,
            page::RowState::Trouble(freely_desktop::theme::Tone::Warning, words.into())
        );
        assert!(!can_start);
    }
}

#[test]
fn the_audio_page_says_what_will_be_heard() {
    let mut view = guide_with_local_speech();
    let prep = view.preparation.as_mut().unwrap();
    prep.inventory = SourceInventory {
        default_microphone: true,
        default_name: None,
        closed: Default::default(),
        microphones: Vec::new(),
        applications: vec![AudioApplication {
            pid: 1,
            bundle_id: "us.zoom.xos".into(),
            name: "zoom.us".into(),
        }],
    };
    let app = |bundle_id: &str| MeetingSystemAudio::Application {
        bundle_id: bundle_id.into(),
    };
    let mut guidance = |language, microphone, system_audio| {
        prep.choices.interface_language = language;
        prep.choices.microphone = microphone;
        prep.choices.system_audio = system_audio;
        guide::audio_guidance(prep)
    };
    let default = MeetingMicrophone::SystemDefault;
    let english = MeetingLanguage::English;
    assert_eq!(
        guidance(english, default.clone(), app("us.zoom.xos")),
        "Freely will hear your microphone and Zoom."
    );
    assert_eq!(
        guidance(
            MeetingLanguage::Russian,
            default.clone(),
            app("us.zoom.xos")
        ),
        "Freely услышит ваш микрофон и Zoom."
    );
    assert_eq!(
        guidance(english, MeetingMicrophone::Off, app("us.zoom.xos")),
        "Freely will hear only Zoom, not you."
    );
    // Everything the Mac plays always names the notifications too.
    assert!(
        guidance(english, default.clone(), MeetingSystemAudio::AllSystemAudio)
            .contains("including notifications")
    );
    // A source that is gone is never said to be heard.
    assert!(!guidance(english, default, app("com.microsoft.teams2")).contains("will hear"));
    // With nothing chosen the page says what there is; the reason beside the
    // dimmed button asks for the choice.
    assert_eq!(
        guidance(english, MeetingMicrophone::Off, MeetingSystemAudio::Off),
        "Your microphone, the app your call is in, or both."
    );
}

#[test]
fn escape_closes_a_rows_choices_before_it_hides_the_panel() {
    let mut view = guide_with_local_speech();
    navigate(&mut view, Action::TranscriptionOnly, SetupPage::Ready);
    // Review has rows too, and Escape goes back there, not here.
    assert!(!view.close_setup_section());
    view.preparation
        .as_mut()
        .unwrap()
        .change_page(SetupPage::Preparation);
    assert!(!view.close_setup_section());
    choose_in_panel(&mut view, Choice::ToggleSection(Section::Answers));
    choose_in_panel(&mut view, Choice::ToggleConnections);
    assert!(view.preparation.as_ref().unwrap().more_connections);
    assert!(view.close_setup_section());
    assert_eq!(view.preparation.as_ref().unwrap().open_section(), None);
    assert!(!view.close_setup_section());
}
