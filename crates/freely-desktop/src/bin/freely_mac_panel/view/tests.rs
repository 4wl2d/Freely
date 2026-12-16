use super::audio::{audio_recovery, meeting_status};
use super::reading::{answer_status, transcript_text};
use super::*;
use crate::view::welcome;
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AudioSourceActivity, MeetingAudioAction, MeetingAudioSource, SessionStatus, TranscriptDetail,
    TranscriptLine,
};
use freely_storage::DesktopLocalSpeechModel;
use uuid::Uuid;

#[test]
fn unknown_helper_status_cannot_offer_actions_on_stale_snapshots() {
    let generation = [7; 16];
    let view = active_panel(SessionSnapshot {
        status: SessionStatus::Unknown("later-status".into()),
        answer: "Earlier answer".into(),
        answer_controls: freely_mac_host::protocol::AnswerControls {
            displayed: Some(generation),
            stop: Some(generation),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(!view.can_quick_actions());
    assert!(!view.can_submit_draft(None));
    assert!(view.answer_control(AnswerAction::Clear).is_none());
    assert!(!view.can_stop_answer(generation));
}

#[test]
fn interface_changes_belong_to_the_visible_window_section_and_current_value() {
    use crate::settings_window::{
        InterfaceChange, SettingsScope, SettingsSection, SharingPreparation,
    };
    use freely_mac_host::protocol::PanelEvent;
    use gpui::WindowId;
    let mut view = active_panel(Default::default());
    let id = WindowId::from(1);
    view.session_running = false;
    let change = InterfaceChange::TextSize {
        expected: 100,
        selected: 150,
    };
    assert!(view.edit_interface(id, change).is_none());
    view.settings = Some(SettingsSurface {
        id,
        answer_options: None,
        accessibility: None,
        instructions_slot: None,
        scope: SettingsScope::Preparation,
        section: SettingsSection::Diagnostics,
        sharing: SharingPreparation::Available,
    });
    assert!(view.edit_interface(id, change).is_none());
    view.settings.as_mut().unwrap().section = SettingsSection::Interface;
    assert!(view.edit_interface(WindowId::from(2), change).is_none());
    assert!(view
        .edit_interface(
            id,
            InterfaceChange::TextSize {
                expected: 125,
                selected: 150
            }
        )
        .is_none());
    assert!(matches!(
        view.edit_interface(id, change),
        Some(PanelEvent::SetTextSize {
            expected: 100,
            selected: 150
        })
    ));
    assert!(view.edit_interface(id, change).is_none());
}

#[test]
fn answer_actions_expire_after_freeze_replacement_pause_or_route_change() {
    let first = [1; 16];
    let second = [2; 16];
    let mut view = active_panel(SessionSnapshot {
        status: SessionStatus::Running,
        answer: "Visible".into(),
        answer_controls: freely_mac_host::protocol::AnswerControls {
            displayed: Some(first),
            can_detail: true,
            ..Default::default()
        },
        ..SessionSnapshot::default()
    });
    let first_request = view.answer_control(AnswerAction::Detailed).unwrap();
    assert!(matches!(
        first_request.message(),
        Message::DisplayedAnswer(AnswerAction::Detailed, id) if id == first
    ));
    view.session.answer_controls.frozen = true;
    assert!(view.answer_control(AnswerAction::Detailed).is_none());
    assert!(view.answer_control(AnswerAction::Unfreeze).is_some());
    view.session.answer_controls.frozen = false;
    view.session.answer_controls.displayed = Some(second);
    assert_ne!(
        view.answer_control(AnswerAction::Detailed),
        Some(first_request)
    );
    view.session.answer_controls.stop = Some(second);
    assert!(view.answer_control(AnswerAction::Clear).is_none());
    view.session.status = SessionStatus::Paused;
    assert!(view.answer_control(AnswerAction::Detailed).is_none());
    assert!(view.answer_control(AnswerAction::Copy).is_some());
    view.session.system_paused = true;
    assert!(view.answer_control(AnswerAction::Copy).is_none());
    view.session.system_paused = false;
    view.select_route(Route::Transcript);
    assert!(view.answer_control(AnswerAction::Copy).is_none());
}

pub(crate) fn active_panel(snapshot: SessionSnapshot) -> PanelView {
    use freely_mac_host::protocol::{MeetingMicrophone, MeetingPreparation, MeetingSystemAudio};

    PanelView::new(
        &PanelSnapshot::default(),
        snapshot,
        true,
        Some(Preparation::new(
            MeetingPreparation {
                onboarding_completed: true,
                interface_language: MeetingLanguage::English,
                speech_language: None,
                microphone: MeetingMicrophone::SystemDefault,
                system_audio: MeetingSystemAudio::Off,
            },
            DesktopLocalSpeechModel::default(),
            welcome::SetupPage::Welcome,
            None,
        )),
        SavedSettings::default(),
        tokio::sync::mpsc::unbounded_channel().0,
    )
}

#[test]
fn locked_guide_allows_only_an_explicit_unlock_on_every_page() {
    use crate::native::meeting_accessibility::MeetingPanelControl;
    use welcome::SetupPage;
    let mut view = active_panel(Default::default());
    view.session_running = false;
    view.preparation
        .as_mut()
        .unwrap()
        .choices
        .onboarding_completed = false;
    assert!(matches!(
        MeetingPanelControl::UnlockPosition.message(),
        crate::Message::SetPositionLock(false)
    ));
    for page in [
        SetupPage::Welcome,
        SetupPage::Audio,
        SetupPage::Speech,
        SetupPage::Models,
        SetupPage::Answers,
        SetupPage::AnswerConnections,
        SetupPage::Ready,
    ] {
        view.preparation.as_mut().unwrap().change_page(page);
        view.position_locked = true;
        assert!(!view.can_show_actions());
        assert!(!view.can_drag());
        assert!(view.can_set_position_lock(false));
        view.position_saving = true;
        assert!(!view.can_set_position_lock(false));
        assert!(!view.can_drag());
        view.position_saving = false;
        view.position_locked = false;
        assert!(view.can_drag());
        assert!(!view.can_set_position_lock(false));
        assert!(!view.can_set_position_lock(true));
    }
    view.position_locked = true;
    view.session_running = true;
    assert!(!view.can_set_position_lock(false));
}

#[test]
fn transcription_only_does_not_offer_ask_quick_actions_or_image_input() {
    let id = Uuid::new_v4();
    let mut session = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some(id.to_string()),
        ..Default::default()
    };
    let mut view = active_panel(session.clone());
    assert!(view.can_submit_draft(Some(id)));
    session.transcription_only = true;
    view.update_session(true, session.clone());
    assert!(matches!(view.route, Route::Transcript));
    assert!(!view.can_submit_draft(Some(id)));
    assert!(!view.can_quick_actions());
    assert!(view.screen_context_route().is_none());
    let restored = active_panel(session);
    assert!(matches!(restored.route, Route::Transcript));
    assert!(!restored.can_control_answer());
    assert!(restored
        .meeting_audio_control(MeetingAudioAction::Pause)
        .is_some());
}

#[test]
fn draft_and_per_source_controls_expire_without_churning_on_level_changes() {
    let session_id = Uuid::new_v4();
    let mut running = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some(session_id.to_string()),
        microphone_activity: AudioSourceActivity::Low,
        ..Default::default()
    };
    let mut view = active_panel(running.clone());
    let action = MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone);
    let initial = view.meeting_audio_control(action).unwrap();
    assert!(view.can_submit_draft(Some(session_id)));
    assert!(!view.can_submit_draft(None));
    running.microphone_activity = AudioSourceActivity::Medium;
    view.update_session(true, running.clone());
    assert!(view.meeting_audio_control(action) == Some(initial));
    running.microphone_activity = AudioSourceActivity::Paused;
    view.update_session(true, running.clone());
    assert!(view.meeting_audio_control(action).is_none());
    running.microphone_activity = AudioSourceActivity::Waiting;
    view.update_session(true, running.clone());
    assert!(view.meeting_audio_control(action).unwrap() != initial);
    running.diagnostics_session_id = Some(Uuid::new_v4().to_string());
    view.update_session(true, running);
    assert!(!view.can_submit_draft(Some(session_id)));
}

#[test]
fn transcript_exposes_interim_speech_and_real_gap_duration_in_both_languages() {
    use freely_mac_host::protocol::TranscriptTiming;
    let speech = TranscriptLine {
        source: "Local microphone".into(),
        text: "Ready".into(),
        timing: Some(TranscriptTiming {
            source: MeetingAudioSource::Microphone,
            start_seconds: 65,
            detail: TranscriptDetail::Interim,
        }),
        scene: None,
    };
    let gap = TranscriptLine {
        source: "Meeting audio".into(),
        text: String::new(),
        timing: Some(TranscriptTiming {
            source: MeetingAudioSource::SystemAudio,
            start_seconds: 67,
            detail: TranscriptDetail::Gap {
                end_seconds: 69,
                lost_tenths: 4,
            },
        }),
        scene: None,
    };
    let lines = [speech, gap];
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        let excerpt = transcript_text(&lines, language);
        assert!(excerpt.contains("01:05"));
        assert!(excerpt.contains("01:07–01:09"));
        assert!(excerpt.contains("0.4"));
        assert!(excerpt.contains("Ready"));
    }
}

#[test]
fn meeting_audio_retry_expires_after_route_or_source_change() {
    use freely_mac_host::protocol::AudioSourceRetry;
    let microphone = AudioSourceRetry {
        session_id: Uuid::new_v4().to_string(),
        source: MeetingAudioSource::Microphone,
    };
    let failed = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some(microphone.session_id.clone()),
        audio_source_retries: vec![microphone.clone()],
        ..SessionSnapshot::default()
    };
    let mut view = active_panel(failed.clone());
    assert!(audio_recovery(&view.session, MeetingLanguage::English)
        .unwrap()
        .contains("microphone access"));
    assert!(audio_recovery(&view.session, MeetingLanguage::Russian)
        .unwrap()
        .contains("микрофону"));
    let retry = |view: &PanelView| view.meeting_audio_retry_control(microphone.source);
    let initial = retry(&view).unwrap();
    assert_eq!(initial.request(), microphone);
    assert!(view
        .meeting_audio_retry_control(MeetingAudioSource::SystemAudio)
        .is_none());

    view.select_route(Route::Transcript);
    view.select_route(Route::Answer);
    let current = retry(&view).unwrap();
    assert!(current != initial);
    view.update_session(
        true,
        SessionSnapshot {
            audio_source_retries: Vec::new(),
            ..failed.clone()
        },
    );
    assert!(retry(&view).is_none());
    assert!(audio_recovery(&view.session, MeetingLanguage::English).is_none());
    view.update_session(true, failed);
    assert!(retry(&view).unwrap() != current);
    view.session.diagnostics_session_id = Some(Uuid::new_v4().to_string());
    assert!(audio_recovery(&view.session, MeetingLanguage::English).is_none());
}

#[test]
fn quiet_streams_need_guidance_until_the_call_has_been_heard() {
    let mut quiet = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some(Uuid::new_v4().to_string()),
        capture_ready: true,
        elapsed_seconds: 5,
        microphone_activity: AudioSourceActivity::High,
        system_audio_activity: AudioSourceActivity::Quiet,
        ..Default::default()
    };
    let mut view = active_panel(quiet.clone());
    assert!(view.waiting_for_call());
    view.update_session(
        true,
        SessionSnapshot {
            system_audio_activity: AudioSourceActivity::Low,
            ..quiet.clone()
        },
    );
    view.update_session(true, quiet.clone());
    assert!(!view.waiting_for_call());
    quiet.diagnostics_session_id = Some(Uuid::new_v4().to_string());
    view.update_session(true, quiet.clone());
    assert!(view.waiting_for_call());
    for activity in [
        AudioSourceActivity::Off,
        AudioSourceActivity::Paused,
        AudioSourceActivity::Unavailable,
    ] {
        quiet.system_audio_activity = activity;
        view.update_session(true, quiet.clone());
        assert!(!view.waiting_for_call());
    }
}

#[test]
fn meeting_status_requires_capture_readiness_before_listening() {
    let mut session = SessionSnapshot {
        status: SessionStatus::Running,
        ..SessionSnapshot::default()
    };
    assert_eq!(
        meeting_status(&session, MeetingLanguage::English),
        "Waiting for audio…"
    );
    assert_eq!(
        meeting_status(&session, MeetingLanguage::Russian),
        "Ожидание звука…"
    );
    session.capture_ready = true;
    assert_eq!(
        meeting_status(&session, MeetingLanguage::English),
        "Listening"
    );
    session.status = SessionStatus::Paused;
    assert_eq!(meeting_status(&session, MeetingLanguage::Russian), "Пауза");
    session.cloud_speech_revoked = true;
    for phase in [
        SessionStatus::Running,
        SessionStatus::Recovering,
        SessionStatus::Paused,
    ] {
        session.status = phase;
        assert!(meeting_status(&session, MeetingLanguage::English).contains("permission withdrawn"));
    }
}

#[test]
fn answer_status_is_hidden_when_the_error_banner_shows_the_same_message() {
    let interrupted = "The connection was interrupted. Any partial answer has been preserved.";
    let mut session = SessionSnapshot {
        generation_status: interrupted.into(),
        error: Some(interrupted.into()),
        ..SessionSnapshot::default()
    };
    assert_eq!(answer_status(&session), None);

    session.error = Some(format!(
        "Meeting cleanup is still in progress.\n{interrupted}"
    ));
    assert_eq!(answer_status(&session), None);

    session.error = Some("The microphone is unavailable.".into());
    assert_eq!(answer_status(&session), Some(interrupted));

    session.error = Some(format!("Log excerpt says {interrupted}"));
    assert_eq!(answer_status(&session), Some(interrupted));

    session.error = None;
    session.generation_status = "Interrupted · partial answer".into();
    assert_eq!(
        answer_status(&session),
        Some("Interrupted · partial answer")
    );
}
