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
        section: SettingsSection::Diagnostics,
        sharing: SharingPreparation::Available,
        ..SettingsSurface::new(id, SettingsScope::Preparation)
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
    // Copying hears and sends nothing, so it also works after the Mac slept.
    view.session.system_paused = true;
    assert!(view.answer_control(AnswerAction::Copy).is_some());
    assert!(view.answer_control(AnswerAction::Detailed).is_none());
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
    for (language, gap) in [
        (
            MeetingLanguage::English,
            "Others · 01:07\nLess than a second was not heard",
        ),
        (
            MeetingLanguage::Russian,
            "Собеседники · 01:07\nМеньше секунды не было слышно",
        ),
    ] {
        let excerpt = transcript_text(&lines, language);
        assert!(excerpt.contains("01:05"));
        assert!(excerpt.contains(gap));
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
        "Waiting for audio"
    );
    assert_eq!(
        meeting_status(&session, MeetingLanguage::Russian),
        "Ждём звук"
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
        assert_eq!(
            meeting_status(&session, MeetingLanguage::English),
            "Cloud audio stopped. You can still ask about what was said."
        );
        assert!(meeting_status(&session, MeetingLanguage::Russian)
            .starts_with("Отправка звука остановлена."));
    }
}

#[test]
fn answer_status_is_hidden_when_the_error_banner_shows_the_same_message() {
    let interrupted = "The connection broke off before the answer was finished.";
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

#[test]
fn an_updated_answer_is_offered_only_while_the_corrected_one_is_on_screen() {
    let generation = [7; 16];
    let mut view = active_panel(SessionSnapshot {
        status: SessionStatus::Running,
        generation_status: "Selected conversation was corrected · request an updated answer".into(),
        answer: "The launch is in May.".into(),
        ..Default::default()
    });
    view.session.answer_controls.displayed = Some(generation);
    assert!(view.can_request_updated_answer(generation));
    // An answer withdrawn before its first word leaves the empty state.
    view.session.answer.clear();
    assert!(!view.can_request_updated_answer(generation));
}

#[test]
fn settings_explains_why_it_waits_and_language_changes_need_the_visible_general_page() {
    use super::settings::SettingsHold;
    use crate::settings_window::{PendingLeave, SettingsScope, SettingsSection};
    let mut view = active_panel(Default::default());
    view.session_running = false;
    let id = gpui::WindowId::from(1);
    view.settings = Some(SettingsSurface::new(id, SettingsScope::Preparation));
    assert_eq!(view.settings_navigation_hold(), None);
    assert!(view.can_press_settings_tabs());

    view.text_size.saving = true;
    assert_eq!(view.settings_navigation_hold(), Some(SettingsHold::Saving));
    view.settings.as_mut().unwrap().leave = Some(PendingLeave::CloseAfterSave);
    assert_eq!(
        view.settings_navigation_hold(),
        Some(SettingsHold::ClosingAfterSave)
    );
    assert!(!view.can_press_settings_tabs());
    view.settings.as_mut().unwrap().leave = None;
    view.settings.as_mut().unwrap().scope = SettingsScope::MeetingAnswerLanguage;
    assert_eq!(
        view.settings_navigation_hold(),
        Some(SettingsHold::SavingOnePage)
    );
    view.text_size.saving = false;
    view.settings.as_mut().unwrap().scope = SettingsScope::Preparation;

    // A question about the editor is only shown while the editor is open.
    view.settings.as_mut().unwrap().leave = Some(PendingLeave::Close);
    assert!(!view.settings_guard_visible(view.settings.as_ref().unwrap()));
    // Save chosen from that question holds the tabs until it finishes.
    view.settings.as_mut().unwrap().leave = Some(PendingLeave::SaveThenClose);
    assert!(!view.can_press_settings_tabs());
    assert_eq!(
        view.settings_navigation_hold(),
        Some(SettingsHold::ClosingAfterSave)
    );
    view.settings.as_mut().unwrap().leave =
        Some(PendingLeave::SaveThenSection(SettingsSection::Privacy));
    assert!(!view.can_press_settings_tabs());
    assert_eq!(view.settings_navigation_hold(), Some(SettingsHold::Saving));
    view.settings.as_mut().unwrap().leave = None;

    let russian = MeetingLanguage::Russian;
    view.settings.as_mut().unwrap().section = SettingsSection::Privacy;
    assert!(!view.choose_interface_language(id, russian));
    view.settings.as_mut().unwrap().section = SettingsSection::Interface;
    assert!(!view.choose_interface_language(gpui::WindowId::from(2), russian));
    assert!(!view.choose_interface_language(id, MeetingLanguage::English));
    assert!(view.choose_interface_language(id, russian));
    assert_eq!(view.settings_language(), russian);
    assert!(!view.choose_interface_language(id, russian));
    for hold in [
        SettingsHold::Saving,
        SettingsHold::SavingOnePage,
        SettingsHold::ClosingAfterSave,
        SettingsHold::Diagnostics,
        SettingsHold::Hiding,
    ] {
        assert_ne!(hold.copy(MeetingLanguage::English), hold.copy(russian));
    }
}

#[test]
fn a_request_shows_the_answer_tab_except_in_a_transcription_only_meeting() {
    let mut view = active_panel(SessionSnapshot {
        status: SessionStatus::Running,
        ..Default::default()
    });
    view.select_route(Route::Transcript);
    view.meeting_ui.unseen_answer = true;
    view.show_requested_answer();
    assert!(matches!(view.route, Route::Answer));
    assert!(!view.meeting_ui.unseen_answer, "the answer is on screen");

    // A request made while the Presentation sheet is open keeps the sheet
    // and the choice in it. The answer marks the Answer tab instead.
    let status = freely_mac_host::protocol::PresentationStatus {
        session_id: "meeting-1".into(),
        output_revision: 1,
        phase: freely_mac_host::protocol::PresentationPhase::Idle,
        source: None,
        current_answer_id: None,
        shows_answer: false,
    };
    let _ = view
        .presentation_picker
        .action(presentation::Action::Open, Some(&status), None);
    assert!(view.presentation_picker.is_open());
    assert!(!view.answer_tab_selected());
    view.show_requested_answer();
    assert!(view.presentation_picker.is_open(), "the sheet stays");
    assert!(!view.answer_tab_selected());
    let mut answering = view.session.clone();
    answering.presentation = Some(status.clone());
    answering.answer_controls.stop = Some([3; 16]);
    view.update_session(true, answering.clone());
    assert!(view.presentation_picker.is_open());
    assert!(view.meeting_ui.unseen_answer, "the Answer tab is marked");
    // Closing the sheet shows the answer, and the mark goes with it.
    view.presentation_picker.close();
    view.note_answer_seen();
    assert!(view.answer_tab_selected());
    assert!(!view.meeting_ui.unseen_answer);

    let mut view = active_panel(SessionSnapshot {
        status: SessionStatus::Running,
        transcription_only: true,
        ..Default::default()
    });
    view.select_route(Route::Transcript);
    view.show_requested_answer();
    assert!(matches!(view.route, Route::Transcript));
}

#[test]
fn a_failure_banner_on_the_page_is_not_repeated_by_the_diagnostics_banner() {
    use super::panel::DiagnosticsShape;
    use welcome::SetupPage;
    let mut view = active_panel(SessionSnapshot::default());
    view.session_running = false;
    let show = |view: &mut PanelView, page, error: &str| {
        view.preparation.as_mut().unwrap().change_page(page);
        view.session.error = Some(error.into());
        view.diagnostics_shape(false)
    };
    // A failed start: Prepare's banner offers Save diagnostics itself.
    let failed = "Freely session launch: No such file or directory";
    assert_eq!(show(&mut view, SetupPage::Preparation, failed), None);
    assert_eq!(show(&mut view, SetupPage::Ready, failed), None);
    // How a meeting ended has its own banner and action too.
    view.preparation.as_mut().unwrap().meeting_ran = true;
    for ended in [
        "Could not confirm that ChatGPT Plan stopped sending requests.",
        freely_mac_host::protocol::GROK_RETIREMENT_UNCONFIRMED,
        "Freely session exited unexpectedly",
        "Meeting cleanup exceeded two seconds.\nDisk full",
    ] {
        assert_eq!(show(&mut view, SetupPage::Preparation, ended), None);
    }
    // An ordinary error from a meeting that ran has no page banner.
    assert_eq!(
        show(&mut view, SetupPage::Preparation, "Disk full"),
        Some(DiagnosticsShape::Banner)
    );
    view.preparation.as_mut().unwrap().meeting_ran = false;
    // Pages without the failure banner keep the diagnostics banner.
    assert_eq!(
        show(&mut view, SetupPage::Audio, failed),
        Some(DiagnosticsShape::Banner)
    );
    // Closing the failure brings up nothing about the same problem.
    view.preparation.as_mut().unwrap().dismissed_error = Some(failed.into());
    assert_eq!(show(&mut view, SetupPage::Preparation, failed), None);
    assert_eq!(show(&mut view, SetupPage::Ready, failed), None);
    view.preparation.as_mut().unwrap().dismissed_error = None;
    // A failure whose fixes leave out Save diagnostics has no lone button
    // above its headline. Actions still offers it.
    assert_eq!(
        show(
            &mut view,
            SetupPage::Preparation,
            "End display sharing before requesting hotkey access"
        ),
        None
    );
    assert!(view.diagnostics_owner(DiagnosticsOrigin::Primary).is_some());
    // A save in progress, and later its outcome, stays in view beside the
    // failure banner.
    assert_eq!(show(&mut view, SetupPage::Preparation, failed), None);
    assert!(view
        .choose_diagnostics(DiagnosticsOrigin::Primary)
        .is_some());
    assert_eq!(
        show(&mut view, SetupPage::Preparation, failed),
        Some(DiagnosticsShape::Controls)
    );
}

#[test]
fn cloud_transcription_is_named_by_its_service_or_by_the_glossary_term() {
    use super::cloud_speech_ui::CloudSpeechPanel;
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
    let mut view = active_panel(Default::default());
    assert_eq!(view.cloud_provider(), None);
    assert_eq!(
        view.cloud_label(MeetingLanguage::English),
        "Cloud transcription"
    );
    assert_eq!(
        view.cloud_label(MeetingLanguage::Russian),
        "Облачная расшифровка"
    );
    view.cloud_speech = CloudSpeechPanel::new(Some(CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::Global,
        "nova-3".into(),
    )));
    assert_eq!(view.cloud_provider(), Some("Deepgram"));
    assert_eq!(
        view.cloud_label(MeetingLanguage::English),
        "Cloud: Deepgram"
    );
    assert_eq!(
        view.cloud_label(MeetingLanguage::Russian),
        "Облако: Deepgram"
    );
}

/// GPUI breaks a line before a curly apostrophe, in the middle of a word, and
/// the transcript has straight ones too.
#[test]
fn words_on_screen_have_straight_apostrophes() {
    fn sources(path: std::path::PathBuf, found: &mut Vec<std::path::PathBuf>) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                sources(entry.unwrap().path(), found);
            }
        } else {
            found.push(path);
        }
    }
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for part in [
        "bin/freely_mac_panel",
        "bin/freely_mac_session",
        "connections",
        "ui",
        "windows_app",
    ] {
        let mut files = Vec::new();
        sources(source.join(part), &mut files);
        for file in files {
            let words = std::fs::read_to_string(&file).unwrap();
            for (at, line) in words.lines().enumerate() {
                let line = line.trim_start();
                // The parts between the quotes of a line are its strings.
                let curly = line.split('"').skip(1).step_by(2).any(|string| {
                    let letters: Vec<char> = string.chars().collect();
                    letters.windows(3).any(|letters| {
                        letters[1] == '\u{2019}'
                            && letters[0].is_ascii_alphabetic()
                            && letters[2].is_ascii_alphabetic()
                    })
                });
                assert!(
                    line.starts_with("//") || !curly,
                    "{}:{}: {line}",
                    file.display(),
                    at + 1
                );
            }
        }
    }
}
