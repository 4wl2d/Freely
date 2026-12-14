//! Exercise the real host dispatch and bounded control queues without
//! opening a GPUI window, enabling global hotkeys or starting capture.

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

fn visible_panel(host: &mut Host) -> (u32, mpsc::Receiver<PanelCommand>) {
    let (process, commands) = Helper::fixture();
    let pid = process.pid();
    assert!(host.show(true));
    host.panel = Some(Panel::new(process, host.revision, None));
    host.panel_event(
        pid,
        PanelEvent::Shown {
            revision: host.revision,
        },
    );
    (pid, commands)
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
    assert!(matches!(commands.try_recv(), Ok(PanelCommand::Hide { .. })));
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
    assert!(host.status().hidden_idle.is_none());
    assert!(!host.status().visible);
    host.event(Event::Drained(Role::Panel, pid)).unwrap();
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
    host.hide();
    host.panel_event(pid, PanelEvent::SetApiAnswerSettings(None));
    host.panel_event(pid, PanelEvent::SetCloudSpeechSettings(None));
    host.panel_event(pid, PanelEvent::SetLocalAnswerSettings(None));
    host.reconcile().unwrap();
    assert!(matches!(commands.try_recv(), Ok(PanelCommand::Hide { .. })));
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
fn hiding_preserves_committed_credentials_even_with_a_full_queue() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
    host.panel_event(
        pid,
        PanelEvent::SetApiAnswerSettings(Some(selected.clone())),
    );
    let panel = host.panel.as_ref().unwrap();
    while panel.process.try_send(PanelCommand::FocusQuestion) == Delivery::Queued {}
    host.hide();
    // A request that raced Hide must never replace the committed receipt.
    host.panel_event(pid, PanelEvent::SetApiAnswerSettings(None));
    host.reconcile().unwrap();
    assert!(commands
        .try_iter()
        .all(|command| matches!(command, PanelCommand::FocusQuestion)));

    host.reconcile().unwrap();
    assert!(matches!(commands.try_recv(), Ok(PanelCommand::Hide { .. })));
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
