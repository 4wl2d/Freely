use super::*;
use crate::windows_app::surface_fixture::meeting_state;
use crate::windows_app::CloudAudio;

fn invoke(live: Option<&LiveMeeting>, status: PrivacyStatus, query: &str) -> Option<Command> {
    let choices = rows(
        live,
        status,
        true,
        Some(false),
        Some(gpui::WindowId::from(17)),
    );
    let mut menu = Menu::new(choices, !query.is_ascii());
    menu.input(Input::Type(query.into()));
    match menu.input(Input::Enter) {
        Effect::Invoke(command) => Some(command),
        _ => None,
    }
}

#[test]
fn meeting_menu_keeps_secondary_commands_searchable_and_end_separate() {
    let live = meeting_state(true);
    let command = |query| invoke(Some(&live), PrivacyStatus::default(), query);
    assert!(matches!(
        command("hint"),
        Some(Command::Quick(QuickAction::Hint))
    ));
    assert!(matches!(
        command("what to say"),
        Some(Command::Quick(QuickAction::Say))
    ));
    assert!(matches!(
        command("уточнить"),
        Some(Command::Quick(QuickAction::Clarify))
    ));
    assert!(matches!(
        command("итоги"),
        Some(Command::Quick(QuickAction::Summary))
    ));
    assert!(matches!(
        command("copy answer"),
        Some(Command::Answer(AnswerAction::Copy, _))
    ));
    assert!(matches!(
        command("закрепить"),
        Some(Command::Answer(AnswerAction::Freeze, _))
    ));
    assert!(matches!(
        command("очистить ответ"),
        Some(Command::Answer(AnswerAction::Clear, _))
    ));
    assert!(matches!(command("select retained"), Some(Command::Select)));
    assert!(matches!(
        command("save transcript"),
        Some(Command::SaveTranscript)
    ));
    assert!(matches!(command("последней реплике"), Some(Command::Jump)));
    assert!(matches!(
        command("pause meeting"),
        Some(Command::Audio(SessionPhase::Running, 0))
    ));
    assert!(matches!(
        command("pause microphone"),
        Some(Command::Source(
            _,
            AudioSource::LocalUser,
            SourceAction::Pause,
            0
        ))
    ));
    assert!(matches!(
        command("приостановить звук компьютера"),
        Some(Command::Source(
            _,
            AudioSource::SystemAudio,
            SourceAction::Pause,
            0
        ))
    ));
    assert!(matches!(
        command("presentation"),
        Some(Command::Presentation)
    ));
    assert!(
        matches!(command("завершить показ"), Some(Command::StopPresentation(id)) if id == gpui::WindowId::from(17))
    );
    assert!(matches!(
        command("language"),
        Some(Command::Preferences(true))
    ));
    assert!(matches!(command("интерфейс"), Some(Command::Shortcuts)));
    assert!(matches!(command("instructions"), Some(Command::Context)));
    assert!(matches!(
        command("lock position"),
        Some(Command::Position(true))
    ));
    assert!(matches!(command("свернуть"), Some(Command::Collapse)));
    assert!(matches!(command("hide freely"), Some(Command::Hide)));
    assert!(matches!(command("end meeting"), Some(Command::End)));
    let mut menu = Menu::new(
        rows(
            Some(&live),
            PrivacyStatus::default(),
            true,
            Some(true),
            None,
        ),
        false,
    );
    menu.input(Input::Previous);
    assert!(matches!(
        menu.input(Input::Enter),
        Effect::Invoke(Command::End)
    ));
}

#[test]
fn privacy_is_independent_of_ai_audio_layout_and_presentation() {
    let mut live = meeting_state(false);
    live.has_answers = false;
    live.transcription_only = true;
    live.cloud_audio = CloudAudio::Sharing;
    assert_eq!(live.pause_control_phase(), Some(SessionPhase::Running));
    live.status.phase = SessionPhase::Paused;
    assert_eq!(live.pause_control_phase(), Some(SessionPhase::Paused));
    live.status.phase = SessionPhase::Recovering;
    assert_eq!(live.pause_control_phase(), None);
    live.expanded = true;
    live.preferences_open = true;
    let status = PrivacyStatus {
        enabled: true,
        failed: true,
    };
    for panel in [None, Some(&live)] {
        assert!(
            matches!(invoke(panel, status, "выключить защиту"), Some(Command::Privacy(shown)) if shown == status)
        );
        assert!(
            matches!(invoke(panel, status, "retry privacy"), Some(Command::RetryPrivacy(shown)) if shown == status)
        );
        assert!(
            matches!(invoke(panel, PrivacyStatus::default(), "turn on screen privacy"), Some(Command::Privacy(shown)) if !shown.enabled)
        );
        assert!(invoke(panel, PrivacyStatus::default(), "retry privacy").is_none());
    }
    assert!(matches!(
        invoke(Some(&live), status, "stop sending"),
        Some(Command::Revoke)
    ));
    assert!(matches!(
        invoke(Some(&live), status, "close meeting preferences"),
        Some(Command::Preferences(false))
    ));
    assert!(invoke(Some(&live), status, "what to say").is_none());
    assert!(invoke(Some(&live), status, "save transcript").is_none());
}
