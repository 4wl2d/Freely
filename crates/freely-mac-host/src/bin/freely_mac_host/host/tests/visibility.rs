use super::*;
use freely_mac_host::protocol::{
    AnswerEdit, LanguageSaveError, MeetingAudioAction, MeetingLanguage, WhisperLanguage,
};

fn hidden(revision: u64) -> PanelEvent {
    PanelEvent::Hidden {
        revision,
        snapshot: PanelSnapshot::default(),
        completed_compact_drag: None,
        completed_expanded_drag: None,
    }
}

#[test]
fn capture_privacy_survives_hide_meeting_end_and_display_share_retirement() {
    let (mut host, _directory) = fixture_host();
    let (pid, panel) = visible_panel(&mut host);
    assert!(!host.status().capture_privacy);
    host.action(ShellAction::Hide);
    host.reconcile().unwrap();
    // A click already sent by the panel can cross a global Hide on the pipe.
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(true));
    host.panel_event(pid, hidden(host.revision));
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(false));
    assert!(host.status().capture_privacy);
    host.action(ShellAction::Show);
    host.reconcile().unwrap();
    assert!(panel
        .try_iter()
        .any(|cmd| matches!(cmd, PanelCommand::Show(launch) if launch.capture_privacy)));
    host.panel_event(
        pid,
        PanelEvent::Shown {
            revision: host.revision,
        },
    );
    end_captured_meeting(&mut host);
    assert!(host.status().capture_privacy);
    assert!(host.begin_display_share());
    host.reconcile().unwrap();
    host.panel_event(pid, hidden(host.revision));
    host.event(Event::Drained(Role::Panel, pid)).unwrap();
    host.reconcile().unwrap();
    assert!(host.status().panel_pid.is_none());
    host.end_display_share();
    let (replacement, _panel) = visible_panel(&mut host);
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(false));
    assert!(host.status().capture_privacy);
    host.panel_event(replacement, PanelEvent::SetCapturePrivacy(false));
    assert!(!host.status().capture_privacy);
}

#[test]
fn rapid_hide_cannot_swallow_privacy_set_before_the_panel_saw_hide() {
    let (mut host, _directory) = fixture_host();
    let (pid, panel) = visible_panel(&mut host);
    host.action(ShellAction::Hide);
    host.reconcile().unwrap();
    host.panel_event(pid, hidden(host.revision));
    panel.try_iter().for_each(drop);
    host.action(ShellAction::Show);
    let revision = host.revision;
    host.reconcile().unwrap();
    assert!(matches!(panel.try_recv(), Ok(PanelCommand::Show(_))));
    // The pending Show was delivered. A second global Hide reaches the
    // host before either the Show receipt or the ensuing privacy click.
    host.action(ShellAction::Hide);
    host.panel_event(pid, PanelEvent::Shown { revision });
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(true));
    host.reconcile().unwrap();
    host.panel_event(pid, hidden(host.revision));
    assert!(!host.status().visible);
    assert!(host.status().capture_privacy);
}

#[test]
fn capture_privacy_retries_without_pausing_or_revoking_meeting_visuals() {
    let (mut host, _directory) = fixture_host();
    let (pid, _panel) = visible_panel(&mut host);
    let revision = host.revision;
    let (process, commands) = Helper::fixture();
    let session_pid = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(true));
    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(SessionCommand::Initialize(start))
            if start.capture_privacy && !start.display_share_active
    ));
    host.session_snapshot.status = SessionStatus::Running;
    let session = host.session.as_mut().unwrap();
    session.screen_owner = Some(revision);
    while session.process.try_send(SessionCommand::RevokeCloudSpeech) == Delivery::Queued {}
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(false));
    host.reconcile().unwrap();
    assert!(commands
        .try_iter()
        .all(|c| matches!(c, SessionCommand::RevokeCloudSpeech)));
    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(SessionCommand::SetCapturePrivacy(false))
    ));
    host.panel_event(pid, PanelEvent::SetCapturePrivacy(true));
    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(SessionCommand::SetCapturePrivacy(true))
    ));
    host.reconcile().unwrap();
    assert!(commands.try_recv().is_err());
    let status = host.status();
    assert!(status.visible && status.capture_privacy && !status.display_share.active);
    assert_eq!(status.revision, revision);
    assert_eq!(status.panel_pid, Some(pid));
    assert_eq!(status.session_pid, Some(session_pid));
    assert_eq!(status.session_status, SessionStatus::Running);
    assert_eq!(host.session.as_ref().unwrap().screen_owner, Some(revision));
}

#[test]
fn progress_survives_rolling_retention_without_reporting_text_gaps_or_drafts() {
    use freely_mac_host::protocol::{
        MeetingAudioSource, TranscriptDetail, TranscriptLine, TranscriptTiming,
    };
    let (mut host, _directory) = fixture_host();
    let line = |start_seconds, detail| TranscriptLine {
        text: "private test speech".into(),
        source: "test".into(),
        timing: Some(TranscriptTiming {
            source: MeetingAudioSource::SystemAudio,
            start_seconds,
            detail,
        }),
        scene: None,
    };
    assert_eq!(host.status().latest_final_start_seconds, None);
    host.session_snapshot.transcript_segments = 2;
    for second in [0, 60, 600, 660] {
        host.session_snapshot.transcript = vec![
            line(second, TranscriptDetail::Final),
            line(second + 1, TranscriptDetail::Interim),
            line(
                second + 2,
                TranscriptDetail::Gap {
                    end_seconds: second + 3,
                    lost_tenths: 10,
                },
            ),
        ];
        let status = host.status();
        assert_eq!(status.latest_final_start_seconds, Some(second));
        assert_eq!(status.transcript_segments, 2);
        assert!(!serde_json::to_string(&status)
            .unwrap()
            .contains("private test speech"));
    }
    host.session_snapshot.transcript.clear();
    assert_eq!(host.status().latest_final_start_seconds, None);
}

#[test]
fn hiding_cannot_swallow_end_or_an_audio_revocation_already_sent_by_the_panel() {
    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    let (process, session) = Helper::fixture();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.session_snapshot = SessionSnapshot {
        status: SessionStatus::Running,
        cloud_speech_active: true,
        diagnostics_session_id: Some("meeting".into()),
        ..Default::default()
    };
    host.reconcile().unwrap();
    session.try_iter().for_each(drop);
    let revision = host.revision;
    host.action(ShellAction::Hide);
    let audio = |id: &str, action| PanelEvent::MeetingAudio {
        revision,
        session_id: id.into(),
        action,
        power_revision: 0,
    };
    host.panel_event(pid, audio("other", MeetingAudioAction::RevokeCloudSpeech));
    host.panel_event(
        pid,
        PanelEvent::Action(ShellAction::Ask {
            question: "stale".into(),
        }),
    );
    host.reconcile().unwrap();
    assert!(session.try_recv().is_err());
    // Every answer request the hidden panel sent counts as refused, so the
    // panel stops waiting for answers that will not come.
    assert_eq!(host.session_snapshot.refusal_revision, 1);
    host.panel_event(
        pid,
        PanelEvent::Action(ShellAction::QuickAction {
            action: freely_mac_host::protocol::MeetingQuickAction::Hint,
        }),
    );
    host.panel_event(
        pid,
        PanelEvent::Action(ShellAction::RetryAnswer {
            generation: [7; 16],
        }),
    );
    host.panel_event(
        pid,
        PanelEvent::EditAnswer {
            revision,
            generation: [7; 16],
            edit: AnswerEdit::Detailed,
        },
    );
    // Other edits ask for no answer and are not counted.
    host.panel_event(
        pid,
        PanelEvent::EditAnswer {
            revision,
            generation: [7; 16],
            edit: AnswerEdit::Freeze,
        },
    );
    host.reconcile().unwrap();
    assert!(session.try_recv().is_err());
    assert_eq!(host.session_snapshot.refusal_revision, 4);
    host.panel_event(pid, audio("meeting", MeetingAudioAction::RevokeCloudSpeech));
    host.reconcile().unwrap();
    assert!(matches!(
        session.try_recv(),
        Ok(SessionCommand::RevokeCloudSpeech)
    ));
    host.panel_event(pid, PanelEvent::Action(ShellAction::End));
    host.reconcile().unwrap();
    assert!(matches!(session.try_recv(), Ok(SessionCommand::End)));
}

#[test]
fn passive_probe_survives_a_full_queue_and_is_sent_once_after_restore() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    host.action(ShellAction::Hide);
    host.reconcile().unwrap();
    host.panel_event(pid, hidden(host.revision));
    let helper = host.panel.as_ref().unwrap();
    while helper.process.try_send(PanelCommand::FocusQuestion) == Delivery::Queued {}
    assert!(host.show(false));
    host.panel_actions.probe_passive = true;
    host.reconcile().unwrap();
    commands.try_iter().for_each(drop);
    host.reconcile().unwrap();
    assert!(commands
        .try_iter()
        .all(|cmd| !matches!(cmd, PanelCommand::ProbePassive)));
    host.panel_event(
        pid,
        PanelEvent::Shown {
            revision: host.revision,
        },
    );
    host.reconcile().unwrap();
    assert_eq!(
        commands
            .try_iter()
            .filter(|cmd| matches!(cmd, PanelCommand::ProbePassive))
            .count(),
        1
    );
    host.reconcile().unwrap();
    assert!(commands
        .try_iter()
        .all(|cmd| !matches!(cmd, PanelCommand::ProbePassive)));
}

#[test]
fn initial_start_does_not_finish_onboarding_until_capture_is_ready() {
    let (mut host, _directory) = fixture_host();
    let store = host.desktop_settings.as_ref().unwrap();
    let mut choices = crate::host::settings::meeting_preparation(&store.read_existing().unwrap());
    choices.microphone = freely_mac_host::protocol::MeetingMicrophone::SystemDefault;
    host.start_prepared(
        freely_mac_host::protocol::MeetingStart {
            request_id: [42; 16],
            preparation: choices,
            context: Default::default(),
            transcription_only: true,
            reviewed_answer: None,
        },
        None,
    );
    assert!(
        !host
            .desktop_settings
            .as_ref()
            .unwrap()
            .read_existing()
            .unwrap()
            .preferences
            .onboarding_completed
    );
    let (process, _commands) = Helper::fixture();
    let pid = process.pid();
    host.session = Some(Session::new(process, host.pending_start.take().unwrap()));
    let state = |ready| {
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            capture_ready: ready,
            status: SessionStatus::Running,
            ..Default::default()
        }))
    };
    host.session_event(pid, state(false));
    host.session_event(pid + 1, state(true));
    assert!(
        !host
            .desktop_settings
            .as_ref()
            .unwrap()
            .read_existing()
            .unwrap()
            .preferences
            .onboarding_completed
    );
    host.session_event(pid, state(true));
    assert!(
        host.desktop_settings
            .as_ref()
            .unwrap()
            .read_existing()
            .unwrap()
            .preferences
            .onboarding_completed
    );
}

#[test]
fn idle_menu_quit_cancels_start_waiting_for_an_owner() {
    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    host.pending_start = Some(PendingStart::default());
    host.panel_event(pid, PanelEvent::Quit);
    assert!(host.quitting && host.pending_start.is_none());
    assert!(host.panel.as_ref().unwrap().is_closing());
}

#[test]
fn busy_does_not_turn_an_ordinary_hide_into_shutdown() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    host.action(ShellAction::Hide);
    host.reconcile().unwrap();
    assert!(matches!(commands.try_recv(), Ok(PanelCommand::Hide { .. })));
    assert!(host.panel.as_ref().unwrap().deadline().is_none());
    host.panel_event(pid, hidden(host.revision));
    assert!(!host.status().visible);
    assert!(!host.panel.as_ref().unwrap().is_closing());
}

#[test]
fn hiding_before_a_language_edit_arrives_settles_the_editor() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let revision = host.revision;
    host.action(ShellAction::Hide);
    host.panel_event(
        pid,
        PanelEvent::SetAnswerLanguage {
            revision,
            request_id: 21,
            session_id: None,
            expected: "en".into(),
            selected: MeetingLanguage::Russian,
        },
    );
    host.panel_event(
        pid,
        PanelEvent::SetWhisperLanguage {
            revision,
            request_id: 22,
            session_id: "expired".into(),
            expected_model: "whisper".into(),
            expected_language: "en".into(),
            selected: WhisperLanguage::Russian,
        },
    );
    host.reconcile().unwrap();
    let mut replies = commands.try_iter().collect::<Vec<_>>();
    // A startup shortcut report can fill the bounded channel before the
    // second receipt. The writer wakes the host after draining.
    host.reconcile().unwrap();
    replies.extend(commands.try_iter());
    assert!(replies.iter().any(|reply| matches!(
        reply,
        PanelCommand::AnswerLanguageResult {
            request_id: 21,
            result: Err(LanguageSaveError::Busy)
        }
    )));
    assert!(replies.iter().any(|reply| matches!(
        reply,
        PanelCommand::WhisperLanguageResult {
            request_id: 22,
            result: Err(LanguageSaveError::Busy)
        }
    )));
}

#[test]
fn rapid_toggles_ignore_stale_replies_and_keep_only_the_latest_target() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let helper = host.panel.as_ref().unwrap();
    while helper.process.try_send(PanelCommand::FocusQuestion) == Delivery::Queued {}
    host.action(ShellAction::Toggle);
    let stale = host.revision;
    host.reconcile().unwrap();
    host.panel_event(pid, hidden(stale));
    assert!(
        host.status().visible,
        "cannot acknowledge an unsent transition"
    );
    for _ in 0..20 {
        host.action(ShellAction::Toggle);
    }
    commands.try_iter().for_each(drop);
    host.reconcile().unwrap();
    let revision = host.revision;
    assert!(
        matches!(commands.try_recv(), Ok(PanelCommand::Hide { revision: sent }) if sent == revision)
    );
    host.panel_event(pid, hidden(stale));
    assert!(host.status().visible);
    host.panel_event(pid, hidden(revision));
    assert!(!host.status().visible);
    host.action(ShellAction::Toggle);
    host.reconcile().unwrap();
    host.panel_event(
        pid,
        PanelEvent::Shown {
            revision: host.revision,
        },
    );
    assert!(host.status().visible);
    assert_eq!(host.status().panel_pid, Some(pid));
    assert!(host.panel_exit.is_none());
}

#[test]
fn quit_and_display_lock_retire_an_already_hidden_panel() {
    for quit in [true, false] {
        let (mut host, _directory) = fixture_host();
        let (pid, commands) = visible_panel(&mut host);
        host.action(ShellAction::Hide);
        host.reconcile().unwrap();
        host.panel_event(pid, hidden(host.revision));
        commands.try_iter().for_each(drop);
        if quit {
            host.panel_event(pid, PanelEvent::Quit);
        } else {
            assert!(host.begin_display_share());
            assert!(!host.status().display_share.ready);
        }
        host.reconcile().unwrap();
        assert!(matches!(
            commands.try_recv(),
            Ok(PanelCommand::Shutdown { .. })
        ));
        assert!(host.panel.as_ref().unwrap().is_closing());
        assert!(!host.shutdown_complete().unwrap());
        assert_eq!(host.quitting, quit);
    }
}
