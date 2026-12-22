//! Exercise the real host dispatch and bounded control queues without
//! opening a GPUI window, enabling global hotkeys or starting capture.

#[cfg(feature = "desktop-release")]
mod placement;
#[cfg(feature = "desktop-release")]
mod visibility;

use super::panel::preparation_snapshot;
use super::test_support::fixture_host;
use super::*;
use crate::host::child::Delivery;
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, PanelCommand, SessionCommand, ShellAction,
};
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};

#[test]
fn start_waits_for_an_owned_settings_lock_but_reports_an_unreadable_lock() {
    use freely_mac_host::local::try_lock_file;
    let (mut host, _directory) = fixture_host();
    let path = Role::ChatGptSettings.lock_path(&host.runtime);
    let lock = try_lock_file(&path).unwrap().unwrap();
    host.pending_start = Some(PendingStart::default());
    host.reconcile().unwrap();
    assert!(host.start_pending());
    assert!(host.session.is_none());
    assert!(host.session_snapshot.error.is_none());

    drop(lock);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    host.reconcile().unwrap();
    assert!(!host.start_pending());
    assert!(host.session.is_none());
    assert_eq!(host.session_snapshot.status, SessionStatus::Failed);
    assert!(host.session_snapshot.error.is_some());
    assert!(host.session_changed);
    assert!(host.wait_timeout().is_none());
}

#[cfg(feature = "desktop-release")]
#[test]
fn show_reports_an_unreadable_settings_lock_instead_of_polling_forever() {
    let (mut host, _directory) = fixture_host();
    std::fs::create_dir(Role::GrokBuildSettings.lock_path(&host.runtime)).unwrap();
    host.show(true);
    host.reconcile().unwrap();
    assert!(!host.desired_visible);
    assert!(host.panel.is_none());
    assert!(host.error.is_some());
    assert!(host.wait_timeout().is_none());
    host.quitting = true;
    assert!(host.shutdown_complete().is_err());
}

pub(super) fn visible_panel(host: &mut Host) -> (u32, mpsc::Receiver<PanelCommand>) {
    let (process, commands) = Helper::fixture();
    let pid = process.pid();
    assert!(host.show(true));
    host.panel = Some(Panel::new(process, host.revision, None));
    host.panel.as_mut().unwrap().verified_for_plan = true;
    host.panel_event(
        pid,
        PanelEvent::Shown {
            revision: host.revision,
        },
    );
    (pid, commands)
}

#[cfg(feature = "desktop-release")]
#[test]
fn normal_hide_keeps_the_panel_and_meeting_alive() {
    let (mut host, _directory) = fixture_host();
    let (pid, panel) = visible_panel(&mut host);
    let (process, _session) = Helper::fixture();
    let session_pid = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    for action in [ShellAction::Hide, ShellAction::Toggle] {
        host.action(action);
        host.reconcile().unwrap();
        assert!(
            !host.panel.as_ref().unwrap().is_closing(),
            "Hide retired GPUI"
        );
        let revision = host.revision;
        host.panel_event(
            pid,
            PanelEvent::Hidden {
                revision,
                snapshot: PanelSnapshot {
                    draft: "work in progress".into(),
                    ..Default::default()
                },
                completed_compact_drag: None,
                completed_expanded_drag: None,
            },
        );
        assert!(!host.status().visible);
        assert_eq!(host.status().draft_utf16_len, 16);
        assert_eq!(host.status().panel_pid, Some(pid));
        assert_eq!(host.status().session_pid, Some(session_pid));
        assert!(host.panel.as_ref().unwrap().deadline().is_none());
        panel.try_iter().for_each(drop);
        host.action(ShellAction::Toggle);
        host.reconcile().unwrap();
        assert!(panel.try_iter().any(|command| matches!(command, PanelCommand::Show(launch) if launch.revision == revision + 1)));
        host.panel_event(pid, PanelEvent::Shown { revision });
        assert!(
            !host.status().visible,
            "a stale acknowledgment must not restore the panel"
        );
        host.panel_event(
            pid,
            PanelEvent::Shown {
                revision: revision + 1,
            },
        );
        assert!(host.status().visible);
        assert_eq!(host.status().panel_pid, Some(pid));
        assert_eq!(host.status().session_pid, Some(session_pid));
    }
}

#[test]
fn display_share_acknowledges_panel_exit_and_requires_an_explicit_show() {
    use freely_mac_host::local::HostStatus;
    use freely_mac_host::protocol::read_message;
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let (client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    host.event(Event::Request(Request::BeginDisplayShare, server))
        .unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(PanelCommand::Shutdown { .. })
    ));
    assert!(!host.status().display_share.ready);
    assert_eq!(host.share_replies.len(), 1);

    // A stale drain notification cannot certify that our panel exited.
    host.event(Event::Drained(Role::Panel, pid + 1)).unwrap();
    host.reconcile().unwrap();
    assert_eq!(host.share_replies.len(), 1);
    host.event(Event::Drained(Role::Panel, pid)).unwrap();
    host.reconcile().unwrap();
    let response: HostStatus = read_message(&mut io::BufReader::new(client))
        .unwrap()
        .unwrap();
    assert!(response.display_share.ready && response.display_share.active);
    assert!(response.panel_pid.is_none());
    assert!(!host.show(true));
    host.end_display_share();
    assert!(!host.show(false));
    assert!(host.show(true));
}

#[cfg(feature = "desktop-release")]
fn end_captured_meeting(host: &mut Host) -> u32 {
    let (process, _session) = Helper::fixture();
    let session_id = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.reconcile().unwrap();
    host.end();
    host.session_event(
        session_id,
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Stopped,
            capture_ready: true,
            ..Default::default()
        })),
    );
    host.session_event(session_id, SessionEvent::HiddenIdleCaptureEnded);
    host.event(Event::Drained(Role::Session, session_id))
        .unwrap();
    host.reconcile().unwrap();
    session_id
}

#[cfg(feature = "desktop-release")]
fn acknowledge_hide(host: &mut Host, pid: u32, panel: mpsc::Receiver<PanelCommand>) -> u64 {
    panel.try_iter().for_each(drop);
    host.action(ShellAction::Hide);
    host.reconcile().unwrap();
    let PanelCommand::Hide { revision } = panel.try_recv().unwrap() else {
        panic!("expected Hide after the meeting ended");
    };
    let hidden = |revision| PanelEvent::Hidden {
        revision,
        snapshot: PanelSnapshot::default(),
        completed_compact_drag: None,
        completed_expanded_drag: None,
    };
    host.panel_event(pid, hidden(revision - 1));
    assert!(host.status().hidden_idle.is_none());
    assert!(host.status().visible);
    host.panel_event(pid, hidden(revision));
    assert!(!host.status().visible);
    assert_eq!(host.status().panel_pid, Some(pid));
    host.reconcile().unwrap();
    revision
}

#[cfg(feature = "desktop-release")]
#[test]
fn a_replacement_panel_cannot_certify_a_predecessors_hidden_idle_cycle() {
    let (mut host, _directory) = fixture_host();
    let (pid, _panel) = visible_panel(&mut host);
    end_captured_meeting(&mut host);
    // The original process vanished without receiving Hide.
    host.event(Event::Drained(Role::Panel, pid)).unwrap();
    host.reconcile().unwrap();
    let (replacement, commands) = visible_panel(&mut host);
    acknowledge_hide(&mut host, replacement, commands);
    assert!(host.status().hidden_idle.is_none());
}

#[cfg(feature = "desktop-release")]
#[test]
fn hidden_idle_requires_session_stop_and_a_matching_hide_receipt() {
    let (mut host, _directory) = fixture_host();
    let (pid, panel) = visible_panel(&mut host);
    let session_id = end_captured_meeting(&mut host);
    let revision = acknowledge_hide(&mut host, pid, panel);
    let receipt = host.status().hidden_idle.unwrap();
    assert_eq!(receipt.panel_pid, pid);
    assert_eq!(receipt.session_pid, session_id);
    assert_eq!(receipt.hide_revision, revision);
    assert!(receipt.acknowledged_monotonic_ns.is_some());
    assert!(host.show(true));
    assert!(host.status().hidden_idle.is_none());
}

#[test]
fn failed_meeting_keeps_only_the_pending_transcription_only_choice() {
    let previous = PanelSnapshot {
        transcription_only: true,
        draft: "Private draft".into(),
        selection: [2, 8],
        compact: true,
        ..Default::default()
    };
    let retry = preparation_snapshot(&previous, false);
    assert!(retry.transcription_only);
    assert!(retry.draft.is_empty());
    assert_eq!(retry.selection, [0, 0]);
    assert!(!retry.compact);
    assert!(!preparation_snapshot(&previous, true).transcription_only);
    assert!(!preparation_snapshot(&PanelSnapshot::default(), false).transcription_only);
}

#[test]
fn closing_panel_receives_rejections_for_uncommitted_connection_changes() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    host.retire_panel();
    host.panel_event(pid, PanelEvent::SetApiAnswerSettings(None));
    host.panel_event(pid, PanelEvent::SetCloudSpeechSettings(None));
    host.panel_event(pid, PanelEvent::SetLocalAnswerSettings(None));
    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(PanelCommand::Shutdown { .. })
    ));
    let mut api = false;
    let mut cloud = false;
    let mut local = false;
    for command in commands.try_iter() {
        match command {
            PanelCommand::ApiAnswerSettingsResult(Err(ApiAnswerSettingsFailure::Rejected(_))) => {
                api = true
            }
            PanelCommand::CloudSpeechSettingsResult(Err(ApiAnswerSettingsFailure::Rejected(_))) => {
                cloud = true
            }
            PanelCommand::LocalAnswerSettingsResult(Err(_)) => local = true,
            _ => panic!("unexpected closing command"),
        }
    }
    assert!(
        api && cloud && local,
        "api={api}, cloud={cloud}, local={local}"
    );
}

#[test]
fn only_a_visible_current_speech_editor_can_publish_or_disconnect() {
    use freely_mac_host::protocol::CloudSpeechSettingsRequest;
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    let selected = CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::Global,
        "nova-3".into(),
    );
    let request = CloudSpeechSettingsRequest {
        expected: None,
        proposed: Some(selected.clone()),
        verified_language: Some("en".into()),
    };
    let event = PanelEvent::PublishCloudSpeech(Box::new(request));
    let frame = serde_json::to_vec(&event).unwrap();
    host.panel_event(pid, serde_json::from_slice(&frame).unwrap());
    let receipt = |host: &mut Host| {
        host.panel
            .as_mut()
            .unwrap()
            .replies
            .cloud_speech
            .take()
            .unwrap()
    };
    assert_eq!(receipt(&mut host).unwrap().saved, Some(selected.clone()));

    host.panel_event(pid, PanelEvent::SetCloudSpeechSettings(None));
    assert!(matches!(
        receipt(&mut host),
        Err(ApiAnswerSettingsFailure::Rejected(_))
    ));
    host.action(ShellAction::Hide);
    host.panel_event(
        pid,
        PanelEvent::PublishCloudSpeech(Box::new(CloudSpeechSettingsRequest {
            expected: Some(selected.clone()),
            proposed: None,
            verified_language: None,
        })),
    );
    assert!(matches!(
        receipt(&mut host),
        Err(ApiAnswerSettingsFailure::Rejected(_))
    ));
    assert_eq!(
        host.desktop_settings
            .as_ref()
            .unwrap()
            .read_existing()
            .unwrap()
            .cloud_speech,
        Some(selected)
    );
}

#[test]
fn confirmed_speech_reconnection_clears_the_host_refusal_for_recreated_panels() {
    use freely_mac_host::protocol::CloudSpeechSettingsRequest;
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
    let route = || {
        CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::Global,
            "nova-3".into(),
        )
    };
    for stale in [true, false] {
        let (mut host, _directory) = fixture_host();
        let (pid, _commands) = visible_panel(&mut host);
        let store = host.desktop_settings.as_ref().unwrap();
        let mut current = store.read_existing().unwrap();
        current.cloud_speech = Some(route());
        store.open_writer().unwrap().save(&current).unwrap();
        host.session_snapshot = SessionSnapshot {
            status: SessionStatus::Stopped,
            rejected_speech_route: Some([1; 32]),
            error: Some("Speech credentials missing".into()),
            ..Default::default()
        };
        host.session_changed = false;
        host.panel_event(
            pid,
            PanelEvent::PublishCloudSpeech(Box::new(CloudSpeechSettingsRequest {
                expected: if stale {
                    Some(route())
                } else {
                    current.cloud_speech
                },
                proposed: Some(route()),
                verified_language: Some(current.preferences.audio.speech_language),
            })),
        );
        assert_eq!(host.session_snapshot.rejected_speech_route.is_some(), stale);
        assert_eq!(host.session_snapshot.error.is_some(), stale);
        assert_eq!(host.session_changed, !stale);
    }
}

#[test]
fn speech_rejection_survives_terminal_cleanup_and_session_exit() {
    let (mut host, _directory) = fixture_host();
    let (process, _commands) = Helper::fixture();
    let pid = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.reconcile().unwrap();
    let stopped = |rejected_speech_route| {
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Stopped,
            rejected_speech_route,
            ..Default::default()
        }))
    };
    host.session_event(pid + 1, stopped(Some([2; 32])));
    assert!(host.session_snapshot.rejected_speech_route.is_none());
    host.session_event(pid, stopped(Some([1; 32])));
    host.session_event(pid, stopped(None));
    host.event(Event::Drained(Role::Session, pid)).unwrap();
    host.reconcile().unwrap();
    assert!(host.session.is_none());
    assert_eq!(host.session_snapshot.rejected_speech_route, Some([1; 32]));
    assert!(!host.session_snapshot.answer_access_denied);
}

#[test]
fn only_the_owned_sessions_latest_access_result_survives_the_stop_snapshot() {
    for recovered in [false, true] {
        let (mut host, _directory) = fixture_host();
        let (process, _commands) = Helper::fixture();
        let pid = process.pid();
        host.session = Some(Session::new(process, PendingStart::default()));
        host.reconcile().unwrap();
        let snapshot = |status, answer_access_denied| {
            SessionEvent::Snapshot(Box::new(SessionSnapshot {
                status,
                answer_access_denied,
                ..Default::default()
            }))
        };
        host.session_event(pid, snapshot(SessionStatus::Running, true));
        host.session_event(pid + 1, snapshot(SessionStatus::Running, false));
        assert!(host.session_snapshot.answer_access_denied);
        if recovered {
            host.session_event(pid, snapshot(SessionStatus::Running, false));
        }
        host.end();
        host.session_event(pid, snapshot(SessionStatus::Stopped, false));
        host.event(Event::Drained(Role::Session, pid)).unwrap();
        host.reconcile().unwrap();
        assert!(host.session.is_none());
        assert_eq!(host.session_snapshot.answer_access_denied, !recovered);
        assert!(host.session_snapshot.answer.is_empty());
    }
}

#[test]
fn old_answer_edits_cannot_displace_a_newer_connection() {
    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    let store = host.desktop_settings.as_ref().unwrap();
    let mut current = store.read_existing().unwrap();
    current
        .select_api_answer(Some(ApiAnswerSettings::new(
            ApiAnswerProvider::Gemini,
            "current".into(),
        )))
        .unwrap();
    store.open_writer().unwrap().save(&current).unwrap();
    for event in [
        PanelEvent::SetApiAnswerSettings(None),
        PanelEvent::PublishApiAnswer {
            expected: Box::default(),
            selection: freely_mac_host::protocol::ApiAnswerSelection::Replace(None),
        },
    ] {
        host.panel_event(pid, event);
        assert_eq!(
            host.desktop_settings
                .as_ref()
                .unwrap()
                .read_existing()
                .unwrap()
                .api_answer,
            current.api_answer
        );
    }
    assert!(host.connection_settings_unconfirmed);
}

#[test]
fn hiding_preserves_committed_credentials_even_with_a_full_queue() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
    host.panel_event(
        pid,
        PanelEvent::PublishApiAnswer {
            expected: Box::default(),
            selection: freely_mac_host::protocol::ApiAnswerSelection::Replace(Some(
                selected.clone(),
            )),
        },
    );
    let panel = host.panel.as_ref().unwrap();
    while panel.process.try_send(PanelCommand::FocusQuestion) == Delivery::Queued {}
    host.retire_panel();
    // A request that raced Hide must never replace the committed receipt.
    host.panel_event(pid, PanelEvent::SetApiAnswerSettings(None));
    host.reconcile().unwrap();
    assert!(commands
        .try_iter()
        .all(|command| matches!(command, PanelCommand::FocusQuestion)));

    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(PanelCommand::Shutdown { .. })
    ));
    let Ok(PanelCommand::ApiAnswerSettingsResult(Ok(update))) = commands.try_recv() else {
        panic!("missing credential receipt");
    };
    assert_eq!(update.saved, Some(selected.clone()));
    assert_eq!(
        host.desktop_settings
            .as_ref()
            .unwrap()
            .read_existing()
            .unwrap()
            .api_answer,
        Some(selected)
    );
    host.reconcile().unwrap();
    assert!(commands.try_recv().is_err());
}

#[test]
fn session_controls_follow_initialization_and_stop_exactly_once() {
    let (mut host, _directory) = fixture_host();
    let (process, commands) = Helper::fixture();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.reconcile().unwrap();
    assert!(matches!(
        commands.try_recv(),
        Ok(SessionCommand::Initialize(_))
    ));
    host.action(ShellAction::ToggleMicrophone);
    assert!(matches!(
        commands.try_recv(),
        Ok(SessionCommand::ToggleMicrophone { .. })
    ));
    host.end();
    let deadline = host.session.as_ref().unwrap().end_deadline().unwrap();
    host.reconcile().unwrap();
    assert!(matches!(commands.try_recv(), Ok(SessionCommand::End)));
    host.end();
    host.action(ShellAction::ToggleMicrophone);
    host.reconcile().unwrap();
    assert_eq!(
        host.session.as_ref().unwrap().end_deadline(),
        Some(deadline)
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_question_from_outside_the_panel_opens_the_answer_and_a_dropped_one_counts_as_refused() {
    use freely_mac_host::protocol::Route;
    let (mut host, _directory) = fixture_host();
    let (_pid, panel) = visible_panel(&mut host);
    let (process, session) = Helper::fixture();
    let session_pid = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.session_snapshot = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some("meeting".into()),
        ..Default::default()
    };
    host.reconcile().unwrap();
    session.try_iter().for_each(drop);
    panel.try_iter().for_each(drop);
    host.panel_snapshot.route = Route::Transcript;
    // The launcher and Shortcuts send the same action as the panel. The
    // request is deliberate, so its answer shows as Hint's does.
    host.action(ShellAction::Ask {
        question: "What is the budget?".into(),
    });
    host.reconcile().unwrap();
    assert!(matches!(
        session.try_recv(),
        Ok(SessionCommand::Ask { question }) if question == "What is the budget?"
    ));
    assert!(panel.try_iter().any(|command| matches!(
        command,
        PanelCommand::ShowAnswer { asked: Some(question) } if question == "What is the budget?"
    )));
    assert_eq!(host.panel_snapshot.route, Route::Answer);
    assert_eq!(host.session_snapshot.refusal_revision, 0);

    // A question the host cannot deliver is refused, and the count stays
    // ahead of the meeting's own count in later snapshots.
    host.session.as_mut().unwrap().screen_revoke_pending = true;
    host.action(ShellAction::Ask {
        question: "Again?".into(),
    });
    assert!(session.try_recv().is_err());
    assert_eq!(host.session_snapshot.refusal_revision, 1);
    assert!(host.session_changed);
    host.session_event(
        session_pid,
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Running,
            refusal_revision: 4,
            ..Default::default()
        })),
    );
    assert_eq!(host.session_snapshot.refusal_revision, 5);

    // A quick action the host keeps from the meeting is counted as well.
    host.session_snapshot.transcription_only = true;
    host.action(ShellAction::QuickAction {
        action: freely_mac_host::protocol::MeetingQuickAction::Hint,
    });
    assert!(session.try_recv().is_err());
    assert_eq!(host.session_snapshot.refusal_revision, 6);
}

#[test]
fn a_question_asked_while_the_meeting_starts_waits_and_only_the_latest_is_sent() {
    use freely_mac_host::protocol::{MeetingQuickAction, Route};
    let (mut host, _directory) = fixture_host();
    let (_pid, panel) = visible_panel(&mut host);
    let (process, session) = Helper::fixture();
    let session_pid = process.pid();
    host.session = Some(Session::new(process, PendingStart::default()));
    host.session_snapshot = SessionSnapshot {
        status: SessionStatus::Preparing,
        ..Default::default()
    };
    panel.try_iter().for_each(drop);
    host.panel_snapshot.route = Route::Transcript;
    // Before the meeting is initialized, and while it prepares, requests
    // from Shortcuts, the launcher or the hotkey wait. The answer opens.
    host.action(ShellAction::Ask {
        question: "Earlier?".into(),
    });
    host.action(ShellAction::QuickAction {
        action: MeetingQuickAction::Hint,
    });
    host.reconcile().unwrap();
    assert!(panel
        .try_iter()
        .any(|command| matches!(command, PanelCommand::ShowAnswer { .. })));
    assert_eq!(host.panel_snapshot.route, Route::Answer);
    assert!(matches!(
        session.try_recv(),
        Ok(SessionCommand::Initialize(_))
    ));
    assert!(session.try_recv().is_err());
    host.action(ShellAction::Ask {
        question: "What is the budget?".into(),
    });
    let preparing = |refusal_revision| {
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Preparing,
            refusal_revision,
            ..Default::default()
        }))
    };
    host.session_event(session_pid, preparing(0));
    host.reconcile().unwrap();
    assert!(session.try_recv().is_err());
    assert_eq!(host.session_snapshot.refusal_revision, 0);
    // Once the meeting listens, the latest request is sent exactly once and
    // nothing counts as refused.
    let running = SessionEvent::Snapshot(Box::new(SessionSnapshot {
        status: SessionStatus::Running,
        ..Default::default()
    }));
    host.session_event(session_pid, running);
    host.reconcile().unwrap();
    assert!(matches!(
        session.try_recv(),
        Ok(SessionCommand::Ask { question }) if question == "What is the budget?"
    ));
    host.reconcile().unwrap();
    assert!(session.try_recv().is_err());
    assert_eq!(host.session_snapshot.refusal_revision, 0);

    // A meeting paused before it ever listened gets the request too. It
    // explains that it is paused, which the host cannot.
    host.session_event(session_pid, preparing(0));
    host.action(ShellAction::Ask {
        question: "Still there?".into(),
    });
    host.session_event(
        session_pid,
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Paused,
            ..Default::default()
        })),
    );
    host.reconcile().unwrap();
    assert!(matches!(
        session.try_recv(),
        Ok(SessionCommand::Ask { question }) if question == "Still there?"
    ));
    assert_eq!(host.session_snapshot.refusal_revision, 0);

    // A meeting that fails before it listens refuses the waiting request,
    // so nothing waits for an answer that cannot come.
    host.session_event(session_pid, preparing(0));
    host.action(ShellAction::QuickAction {
        action: MeetingQuickAction::Hint,
    });
    host.session_event(
        session_pid,
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status: SessionStatus::Failed,
            ..Default::default()
        })),
    );
    host.reconcile().unwrap();
    assert!(session.try_iter().all(|command| !matches!(
        command,
        SessionCommand::QuickAction { .. } | SessionCommand::Ask { .. }
    )));
    assert_eq!(host.session_snapshot.refusal_revision, 1);
}
