use super::*;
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
            navigate(&mut view, Action::ConfirmSpeech, SetupPage::Speech);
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

fn select_local_provider(view: &mut PanelView) {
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
        ModelState::Downloading,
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
    navigate(&mut view, Action::UseAi, SetupPage::Answers);
    select_local_provider(&mut view);
    assert!(view
        .selected_answer_details()
        .unwrap()
        .contains("fixture-model"));
    view.local_answers.as_mut().unwrap().open = true;
    navigate(&mut view, Action::UseAi, SetupPage::Answers);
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
    assert!(guide::audio_guidance(prep).contains("No microphone"));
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
    assert!(guide::audio_guidance(prep).contains("Microphone only"));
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
    assert!(guide::audio_guidance(view.preparation.as_ref().unwrap()).contains("refresh"));
    choose_in_panel(&mut view, Choice::SystemAudio(MeetingSystemAudio::Off));
    navigate(&mut view, Action::ConfirmAudio, SetupPage::Speech);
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
    assert_eq!(status(&view), "Transcription only");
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
