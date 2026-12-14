use super::*;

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
    prep.pending_transcription = Some([1; 16]);
    prep.session_started();
    assert!(prep.transcription_only);
    prep.pending_transcription = Some([2; 16]);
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
