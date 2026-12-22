use super::*;
use crate::windows_app::surface_fixture::meeting_state;
use crate::windows_app::CloudAudio;

fn facts(privacy: PrivacyStatus) -> Facts {
    Facts {
        privacy,
        can_hide: true,
        position_locked: Some(false),
        can_start: true,
        presentation: Some(gpui::WindowId::from(17)),
    }
}

fn menu(live: Option<&LiveMeeting>, facts: Facts, russian: bool) -> Menu<Command> {
    let rows = match live {
        Some(live) => meeting_rows(live, facts),
        None => setup_rows(facts),
    };
    Menu::new(rows, russian)
}

fn invoke(live: Option<&LiveMeeting>, status: PrivacyStatus, query: &str) -> Option<Command> {
    let mut menu = menu(live, facts(status), !query.is_ascii());
    menu.input(Input::Type(query.into()));
    match menu.input(Input::Enter) {
        Effect::Invoke(command) => Some(command),
        _ => None,
    }
}

#[test]
fn only_commands_that_the_strip_can_show_return_to_it() {
    let live = meeting_state(true);
    let fits = |query| {
        invoke(Some(&live), PrivacyStatus::default(), query).map(|command| command.fits_the_strip())
    };
    for query in ["hint", "copy answer", "pause"] {
        assert_eq!(fits(query), Some(true), "{query}");
    }
    for query in ["select transcript", "meeting preferences", "end meeting"] {
        assert_eq!(fits(query), Some(false), "{query}");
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
    for query in ["select retained", "выделить текст"] {
        assert!(matches!(command(query), Some(Command::Select)), "{query}");
    }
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
        command("приостановить звук встречи"),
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
    // The earlier name still finds the row.
    for query in ["завершить показ", "остановить презентацию"] {
        assert!(
            matches!(command(query), Some(Command::StopPresentation(id)) if id == gpui::WindowId::from(17)),
            "{query}"
        );
    }
    assert!(matches!(
        command("language"),
        Some(Command::Preferences(true))
    ));
    // The glossary says "расшифровка"; the older "распознавание" still finds
    // the same row.
    for query in ["язык расшифровки", "язык распознавание"] {
        assert!(
            matches!(command(query), Some(Command::Preferences(true))),
            "{query}"
        );
    }
    // The whole group matches; its first row is about the look of the panel.
    for query in ["интерфейс", "interface", "вид", "прозрачность"] {
        assert!(
            matches!(command(query), Some(Command::Shortcuts)),
            "{query}"
        );
    }
    assert!(matches!(command("instructions"), Some(Command::Context)));
    assert!(matches!(
        command("lock position"),
        Some(Command::Position(true))
    ));
    assert!(matches!(command("свернуть"), Some(Command::Collapse)));
    assert!(matches!(command("hide freely"), Some(Command::Hide)));
    assert!(matches!(command("end meeting"), Some(Command::End)));
    let mut menu = menu(Some(&live), facts(PrivacyStatus::default()), false);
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

#[test]
fn pages_that_would_open_behind_the_screen_question_wait_for_it() {
    let mut live = meeting_state(true);
    let facts = Facts {
        presentation: None,
        ..facts(PrivacyStatus::default())
    };
    let queries = [
        "presentation",
        "meeting preferences",
        "параметры встречи",
        "what to say",
    ];
    let run = |live: &LiveMeeting, query: &str| {
        let mut menu = menu(Some(live), facts, !query.is_ascii());
        menu.input(Input::Type(query.into()));
        (
            matches!(menu.input(Input::Enter), Effect::Invoke(_)),
            menu.selection_text(),
        )
    };
    for query in queries {
        assert!(run(&live, query).0, "{query}");
    }
    live.screen_control = crate::windows_app::screen_context::ScreenControls::reviewing();
    for query in queries {
        let (ran, told) = run(&live, query);
        assert!(!ran, "{query}");
        assert!(
            told.contains("Finish with the picture") || told.contains("Сначала закончите"),
            "{told}"
        );
    }
    // A paused meeting does not show that page, so it holds nothing back.
    live.status.phase = SessionPhase::Paused;
    for query in ["presentation", "meeting preferences"] {
        assert!(run(&live, query).0, "{query}");
    }
}

#[test]
fn unavailable_rows_name_the_reason_they_show() {
    let live = meeting_state(true);
    let menu = menu(Some(&live), facts(PrivacyStatus::default()), false);
    // Detailed answer stays listed, unavailable, until a question has a
    // completed answer; the synthetic answer is still streaming.
    let reason = (0..64)
        .find_map(|index| menu.row_reason(index))
        .expect("an unavailable answer command is listed");
    assert_eq!(
        row_name("Copy answer", Some(reason)),
        format!("Copy answer · {reason}")
    );
    assert_eq!(
        row_name("Save transcript…", Some("No transcript yet")),
        "Save transcript · No transcript yet"
    );
    assert_eq!(row_name("Hint", None), "Hint");
}

#[test]
fn an_answer_that_a_page_covers_has_no_commands() {
    let mut live = meeting_state(true);
    live.answer.controls.stop = Some(GenerationId::new());
    let listed = |live: &LiveMeeting, query: &str| {
        let mut menu = menu(Some(live), facts(PrivacyStatus::default()), false);
        menu.input(Input::Type(query.into()));
        menu.selection_text()
    };
    let answer = [
        "Stop answer",
        "Copy answer",
        "Pin answer",
        "More detail",
        "Clear answer",
    ];
    for name in answer {
        assert!(listed(&live, name).contains(name), "{name}");
    }
    live.presentation.picker = Some(presentation::SourcePicker::running());
    for name in answer {
        assert!(!listed(&live, name).contains(name), "{name}");
    }
    // A new answer can still be asked for: it takes the page's place.
    assert!(matches!(
        invoke(Some(&live), PrivacyStatus::default(), "what to say"),
        Some(Command::Quick(QuickAction::Say))
    ));
}

#[test]
fn clearing_an_answer_asks_in_its_row_and_escape_takes_the_question_back() {
    let live = meeting_state(true);
    let mut menu = menu(Some(&live), facts(PrivacyStatus::default()), true);
    menu.input(Input::Type("очистить ответ".into()));
    assert!(matches!(menu.input(Input::Enter), Effect::Stay));
    assert!(matches!(menu.input(Input::Dismiss), Effect::Stay));
    assert!(matches!(menu.input(Input::Enter), Effect::Stay));
    assert!(matches!(
        menu.input(Input::Enter),
        Effect::Invoke(Command::Answer(AnswerAction::Clear, _))
    ));
}

#[test]
fn requests_that_have_to_wait_stay_listed_with_the_reason() {
    let mut live = meeting_state(true);
    live.status.phase = SessionPhase::Paused;
    let found = |live: &LiveMeeting, query: &str| {
        let mut menu = menu(Some(live), facts(PrivacyStatus::default()), false);
        menu.input(Input::Type(query.into()));
        let ran = menu.input(Input::Enter);
        (matches!(ran, Effect::Invoke(_)), menu.selection_text())
    };
    for query in ["what to say", "clear answer"] {
        let (ran, status) = found(&live, query);
        assert!(!ran, "{query}");
        assert!(status.contains("Resume the meeting first"), "{status}");
    }
    // A paused meeting still lets the answer be copied.
    assert!(found(&live, "copy answer").0);
}

#[test]
fn a_start_that_is_not_ready_says_so_before_a_meeting() {
    let ready = facts(PrivacyStatus::default());
    let run = |facts| {
        let mut menu = menu(None, facts, true);
        menu.input(Input::Type("начать".into()));
        menu.input(Input::Enter)
    };
    assert!(matches!(run(ready), Effect::Invoke(Command::Start)));
    let waiting = Facts {
        can_start: false,
        ..ready
    };
    assert!(matches!(run(waiting), Effect::Stay));
    assert!(matches!(
        invoke(None, PrivacyStatus::default(), "настройки"),
        Some(Command::Settings(Section::Interface))
    ));
}
